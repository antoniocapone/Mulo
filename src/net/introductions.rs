//! What nodes tell each other about themselves: what they are called, and for
//! how long their machine is still lent.
//!
//! The connection proves who is speaking, so nobody can speak for someone else.
//! Whatever makes no sense is ignored.

use anyhow::Result;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::{NodeId, names};
use crate::availability::Availability;
use crate::node::Node;
use crate::quantity::TimeSpan;

/// More than an introduction with the longest name can take.
const MOST_BYTES: usize = 512;

/// For example `{"name": "office pc", "lent_for": "10m"}`.
#[derive(Serialize, Deserialize)]
struct Introduction {
    name: String,
    /// Missing if no end is in sight, and `0s` if the machine is not lent now.
    /// It is not a time of the day, because two clocks may disagree.
    lent_for: Option<TimeSpan>,
}

/// Introduces us to the other node, and again whenever something changes, until
/// the connection ends.
pub async fn tell_ours(node: &Node, connection: &Connection) {
    let mut our_name = node.name.subscribe();
    loop {
        let name = our_name.borrow_and_update().clone();
        let availability = node.queue.availability();
        let ours = Introduction { name, lent_for: availability.time_left() };
        if tell(&ours, connection).await.is_err() {
            return; // The connection has ended.
        }
        tokio::select! {
            Ok(()) = our_name.changed() => {}
            () = node.queue.wait_for_a_change_of(availability) => {}
            _ = connection.closed() => return,
        }
    }
}

async fn tell(introduction: &Introduction, connection: &Connection) -> Result<()> {
    let mut stream = connection.open_uni().await?;
    stream.write_all(&serde_json::to_vec(introduction)?).await?;
    Ok(stream.finish()?)
}

/// Remembers what the other node says about itself, until the connection ends.
pub async fn learn_theirs(node: &Node, connection: &Connection) {
    let other = connection.remote_id();
    while let Ok(mut stream) = connection.accept_uni().await {
        let Ok(text) = stream.read_to_end(MOST_BYTES).await else { continue };
        let Ok(theirs) = serde_json::from_slice::<Introduction>(&text) else { continue };
        node.network.has_said(other, Availability::from_time_left(theirs.lent_for));
        rename(node, other, &names::clean(&theirs.name, other));
    }
}

fn rename(node: &Node, other: NodeId, name: &str) {
    let before = node.name_of(other);
    match node.ledger.rename(other, name) {
        Ok(true) => info!("{before} is now called {name}"),
        Ok(false) => {}
        Err(error) => warn!("cannot remember that {before} is now {name}: {error:#}"),
    }
}
