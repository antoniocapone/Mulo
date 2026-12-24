//! Finds the other nodes on the local network, without any configuration.
//!
//! It uses mDNS, the way computers find printers, because firewalls usually
//! let it through. What a node announces here proves nothing: it only becomes
//! certain when a connection is made and its key is checked.
//!
//! iroh can find nodes too, but it does not follow a laptop to another network,
//! and now and then it announced a node without its name.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use swarm_discovery::{Discoverer, Peer};
use tokio::runtime::Handle;
use tokio::time::sleep;
use tracing::warn;

use super::{NodeId, fingerprint};
use crate::runner::printable;

/// What tells our announcements from those of printers and televisions.
const SERVICE: &str = "mulo";
const NAME: &str = "name";
const LONGEST_NAME: usize = 40;
/// Where announcements go. All computers use this address for mDNS.
const EVERYONE: (Ipv4Addr, u16) = (Ipv4Addr::new(224, 0, 0, 251), 5353);
const TIME_BETWEEN_CHECKS: Duration = Duration::from_secs(2);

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
    /// mDNS only works on the network that is there when it starts. So it has
    /// to start again whenever a laptop joins a network or moves to another.
    pub async fn watch(self, own_id: NodeId, own_name: String, port: u16) {
        loop {
            if let Some(address) = own_address() {
                let result = self.watch_from(address, own_id, &own_name, port).await;
                self.0.lock().unwrap().clear();
                if let Err(error) = result {
                    warn!("cannot look for other nodes: {error:#}");
                }
            }
            sleep(TIME_BETWEEN_CHECKS).await;
        }
    }

    /// Goes on until this machine no longer has this address.
    async fn watch_from(&self, address: IpAddr, id: NodeId, name: &str, port: u16) -> Result<()> {
        let neighbours = self.clone();
        let _runs_until_dropped = Discoverer::new_interactive(SERVICE.into(), id.to_z32())
            .with_addrs(port, [address])
            .with_txt_attributes([(NAME.into(), Some(short_name(name)))])?
            .with_callback(move |other, heard| match NodeId::from_z32(other) {
                Ok(other) if other != id => neighbours.update(other, heard),
                _ => {}
            })
            .spawn(&Handle::current())?;

        while own_address() == Some(address) {
            sleep(TIME_BETWEEN_CHECKS).await;
        }
        Ok(())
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

/// The address of this machine on its local network, if it is on one.
fn own_address() -> Option<IpAddr> {
    // This sends nothing: the system just picks the network it would use.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(EVERYONE).ok()?;
    let address = socket.local_addr().ok()?.ip();
    is_local(address).then_some(address)
}

fn is_local(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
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
    fn a_node_without_a_name_is_called_by_its_fingerprint() {
        let id = iroh::SecretKey::from_bytes(&[1; 32]).public();
        assert_eq!(name_or_fingerprint("laptop", id), "laptop");
        assert_eq!(name_or_fingerprint("", id), fingerprint(id));
        assert_eq!(name_or_fingerprint(" \n ", id), fingerprint(id));
    }
}
