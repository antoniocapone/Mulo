//! What nodes tell each other about themselves: what they are called, for how long
//! their machine is still lent, how to wake it if that is allowed, and which
//! questions they can answer.
//!
//! The connection proves who is speaking, so nobody can speak for someone else.
//! Whatever makes no sense is ignored.

use anyhow::Result;
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use super::waking::Waking;
use super::{NodeId, REVISION, Said, names};
use crate::availability::Availability;
use crate::node::Node;
use crate::quantity::TimeSpan;

/// More than an introduction with the longest name can take.
const MOST_BYTES: usize = 512;

/// For example `{"name": "office pc", "lent_for": "10m", "revision": 1}`.
#[derive(Serialize, Deserialize)]
struct Introduction {
    name: String,
    /// Missing if no end is in sight, and `0s` if the machine is not lent now.
    /// It is not a time of the day, because two clocks may disagree.
    lent_for: Option<TimeSpan>,
    /// Missing if nobody may wake this machine, or if nobody could.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waking: Option<Waking>,
    /// The first versions of Mulo do not say it.
    #[serde(default)]
    revision: u32,
}

/// Introduces us to the other node, and again whenever something changes, until
/// the connection ends.
pub async fn tell_ours(node: &Node, connection: &Connection) {
    let mut our_name = node.name.subscribe();
    loop {
        let name = our_name.borrow_and_update().clone();
        let (availability, waking) = (node.queue.availability(), node.waking());
        let lent_for = availability.time_left();
        let ours = Introduction { name, lent_for, waking: waking.clone(), revision: REVISION };
        let has_changed = |now| now != availability || node.waking() != waking;
        if tell(&ours, connection).await.is_err() {
            return; // The connection has ended.
        }
        tokio::select! {
            Ok(()) = our_name.changed() => {}
            () = node.queue.wait_for_availability(has_changed) => {}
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
        let availability = Availability::from_time_left(theirs.lent_for);
        node.network.has_said(other, Said { availability, revision: theirs.revision });
        rename(node, other, &names::clean(&theirs.name, other));
        if let Err(error) = node.ledger.remember_waking(other, theirs.waking.as_ref()) {
            warn!("cannot remember how to wake {}: {error:#}", node.name_of(other));
        }
    }
}

fn rename(node: &Node, other: NodeId, name: &str) {
    let before = node.name_of(other);
    match node.ledger.rename(other, name) {
        Ok(true) => info!("{before} now calls itself {name}"),
        Ok(false) => {}
        Err(error) => warn!("cannot remember that {before} is now {name}: {error:#}"),
    }
}
