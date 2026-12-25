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
use tokio::sync::watch;
use tracing::warn;

use super::{NodeId, names};

/// What tells our announcements from those of printers and televisions.
const SERVICE: &str = "mulo";
const NAME: &str = "name";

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
    /// to start again whenever a laptop joins a network or moves to another. It
    /// also does when our owner changes the name of this machine.
    pub async fn watch(
        self,
        mut own_address: impl Watcher<Value = EndpointAddr>,
        mut own_name: watch::Receiver<String>,
        port: u16,
    ) {
        loop {
            let name = own_name.borrow_and_update().clone();
            let running = self.announce(&own_address.get(), name, port);
            if let Err(error) = &running {
                warn!("cannot look for other nodes: {error:#}");
            }
            let is_running = tokio::select! {
                address = own_address.updated() => address.is_ok(),
                name = own_name.changed() => name.is_ok(),
            };
            if !is_running {
                return; // This node has stopped.
            }
            drop(running);
            self.0.lock().unwrap().clear();
        }
    }

    /// Goes on in the background until the result is dropped.
    fn announce(&self, own: &EndpointAddr, name: String, port: u16) -> Result<Option<DropGuard>> {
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
            .with_txt_attributes([(NAME.into(), Some(name))])?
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
        neighbours.insert(id, Neighbour { name: names::clean(name, id), addresses });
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
}
