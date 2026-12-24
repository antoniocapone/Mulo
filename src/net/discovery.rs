//! Finds the other nodes on the local network, without any configuration.
//!
//! It uses mDNS, the way computers find printers, because firewalls usually
//! let it through. What a node announces here proves nothing: it only becomes
//! certain when a connection is made and its key is checked.
//!
//! iroh can find nodes too, but it does not follow a laptop to another network,
//! and now and then it announced a node without its name.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use iroh::{EndpointAddr, Watcher};
use swarm_discovery::{Discoverer, DropGuard, IpClass, Peer};
use tokio::runtime::Handle;
use tracing::warn;

use super::{NodeId, fingerprint};
use crate::runner::printable;

/// What tells our announcements from those of printers and televisions.
const SERVICE: &str = "mulo";
const NAME: &str = "name";
const LONGEST_NAME: usize = 40;

/// What a node nearby says about itself.
#[derive(Clone)]
pub struct Neighbour {
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

/// The nodes around us.
#[derive(Clone, Default)]
pub struct Neighbours(Arc<Mutex<BTreeMap<NodeId, Neighbour>>>);

impl Neighbours {
    pub fn list(&self) -> BTreeMap<NodeId, Neighbour> {
        self.0.lock().unwrap().clone()
    }

    /// Announces this node and listens to the others, for as long as it runs.
    ///
    /// mDNS only works on the networks that are there when it starts. So it has
    /// to start again whenever a laptop joins a network or moves to another.
    pub async fn watch(
        self,
        mut own_address: impl Watcher<Value = EndpointAddr>,
        own_name: String,
        port: u16,
    ) {
        loop {
            let running = self.announce(&own_address.get(), &own_name, port);
            if let Err(error) = &running {
                warn!("cannot look for other nodes: {error:#}");
            }
            if own_address.updated().await.is_err() {
                return; // This node has stopped.
            }
            drop(running);
            self.0.lock().unwrap().clear();
        }
    }

    /// Goes on in the background until the result is dropped.
    fn announce(&self, own: &EndpointAddr, name: &str, port: u16) -> Result<Option<DropGuard>> {
        let networks = local_addresses(own);
        if networks.is_empty() {
            return Ok(None);
        }
        let (neighbours, own_id) = (self.clone(), own.id);
        let running = Discoverer::new_interactive(SERVICE.into(), own_id.to_z32())
            .with_ip_class(IpClass::V4Only)
            .with_addrs(port, networks.iter().copied().map(IpAddr::V4))
            // On all of them, because the main one may be a VPN.
            .with_multicast_interfaces_v4(networks)
            .with_txt_attributes([(NAME.into(), Some(short_name(name)))])?
            .with_callback(move |id, heard| match NodeId::from_z32(id) {
                Ok(id) if id != own_id => neighbours.update(id, heard),
                _ => {}
            })
            .spawn(&Handle::current())?;
        Ok(Some(running))
    }

    fn update(&self, id: NodeId, heard: &Peer) {
        let mut neighbours = self.0.lock().unwrap();
        if heard.is_expiry() {
            neighbours.remove(&id);
            return;
        }
        let name = heard.txt_attribute(NAME).flatten().unwrap_or_default();
        let addresses = heard.addrs().iter().copied().map(SocketAddr::from).collect();
        neighbours.insert(id, Neighbour { name: name_or_fingerprint(name, id), addresses });
    }
}

/// The addresses of this machine that only make sense on a local network. The
/// others are not announced.
fn local_addresses(own: &EndpointAddr) -> Vec<Ipv4Addr> {
    let is_local = |address: &SocketAddr| match address.ip() {
        IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => Some(ip),
        _ => None,
    };
    own.ip_addrs().filter_map(is_local).collect()
}

/// Names are chosen by other people, so they may hold anything, or nothing.
fn name_or_fingerprint(name: &str, id: NodeId) -> String {
    match short_name(name) {
        name if name.is_empty() => fingerprint(id),
        name => name,
    }
}

fn short_name(name: &str) -> String {
    printable(name).trim().chars().take(LONGEST_NAME).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_on_the_internet_are_not_announced() {
        let id = iroh::SecretKey::from_bytes(&[1; 32]).public();
        let addresses = ["192.168.1.7:47600", "8.8.8.8:47600", "127.0.0.1:47600"];
        let own = addresses
            .iter()
            .fold(EndpointAddr::new(id), |own, address| own.with_ip_addr(address.parse().unwrap()));
        assert_eq!(local_addresses(&own), [Ipv4Addr::new(192, 168, 1, 7)]);
    }

    #[test]
    fn a_node_without_a_name_is_called_by_its_fingerprint() {
        let id = iroh::SecretKey::from_bytes(&[1; 32]).public();
        assert_eq!(name_or_fingerprint("laptop", id), "laptop");
        assert_eq!(name_or_fingerprint("", id), fingerprint(id));
        assert_eq!(name_or_fingerprint(" \n ", id), fingerprint(id));
    }
}
