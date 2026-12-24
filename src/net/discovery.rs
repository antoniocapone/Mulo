//! Finds the other nodes on the local network, without any configuration.
//!
//! It uses mDNS, the way computers find printers, because firewalls usually
//! let it through. What a node announces here proves nothing: it only becomes
//! certain when a connection is made and its key is checked.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use iroh::address_lookup::{AddrFilter, UserData};
use iroh::{Endpoint, TransportAddr};
use iroh_mdns_address_lookup::{DiscoveryEvent, MdnsAddressLookup};

use super::NodeId;
use crate::runner::printable;

const SERVICE: &str = "mulo";
const LONGEST_NAME: usize = 40;

/// The nodes around us, with the names they claim to have.
#[derive(Clone, Default)]
pub struct Neighbours(Arc<Mutex<BTreeMap<NodeId, String>>>);

impl Neighbours {
    pub fn list(&self) -> BTreeMap<NodeId, String> {
        self.0.lock().unwrap().clone()
    }

    /// Announces this node, and keeps watching for others in the background.
    pub async fn watch(endpoint: &Endpoint, own_name: &str) -> Result<Neighbours> {
        let announced_name: UserData = short_name(own_name).parse()?;
        endpoint.set_user_data_for_address_lookup(Some(announced_name));
        let mdns = MdnsAddressLookup::builder()
            .service_name(SERVICE)
            .addr_filter(AddrFilter::new(|addresses| {
                Cow::Owned(addresses.iter().filter(|address| is_local(address)).cloned().collect())
            }))
            .build(endpoint.id())
            .context("cannot look for other nodes on this network")?;
        endpoint.address_lookup()?.add(mdns.clone());

        let neighbours = Neighbours::default();
        let found = neighbours.clone();
        let mut events = mdns.subscribe().await;
        tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let mut neighbours = found.0.lock().unwrap();
                match event {
                    DiscoveryEvent::Discovered { endpoint_info, .. } => {
                        let name = endpoint_info.user_data().map(|name| short_name(name.as_ref()));
                        neighbours.insert(endpoint_info.endpoint_id, name.unwrap_or_default());
                    }
                    DiscoveryEvent::Expired { endpoint_id } => {
                        neighbours.remove(&endpoint_id);
                    }
                    _ => {}
                }
            }
        });
        Ok(neighbours)
    }
}

/// Names are chosen by other people, so they may hold anything.
fn short_name(name: &str) -> String {
    printable(name).chars().take(LONGEST_NAME).collect()
}

/// Whether an address belongs to a local network. Others are not announced.
fn is_local(address: &TransportAddr) -> bool {
    match address {
        TransportAddr::Ip(address) => match address.ip() {
            std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
            std::net::IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
        },
        _ => false,
    }
}
