//! Tells the machines that keep our trainings which ones we still want, and in which order.
//!
//! A training may be cancelled, or go on elsewhere, while its keeper is out of reach. That
//! machine still has the instructions, so it would go on with the training every time that
//! we are away. Both sides compare what they know whenever they meet.

use std::time::Duration;

use anyhow::{Result, bail};
use iroh::endpoint::Connection;
use tokio::time::sleep;
use tracing::{debug, info};

use super::WITH_ERRANDS;
use super::protocol::{Conversation, Message};
use crate::net::NodeId;
use crate::node::Node;

/// If a machine does not answer, we try again after this time.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(10);

/// Lets another machine know what we want from it, now and every time that this changes,
/// until the connection ends.
pub async fn tell_ours(node: &Node, connection: &Connection) {
    let other = connection.remote_id();
    let tell = async {
        if !node.network.knows(other, WITH_ERRANDS).await {
            return;
        }
        let mut changes = node.jobs.keepers.changes();
        loop {
            changes.mark_unchanged();
            let compared = compare(node, connection).await;
            if let Err(error) = &compared {
                debug!("cannot ask {} what it keeps for us: {error:#}", node.name_of(other));
            }
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return },
                () = sleep(TIME_TO_TRY_AGAIN), if compared.is_err() => {}
            }
        }
    };
    tokio::select! {
        () = tell => {}
        _ = connection.closed() => {}
    }
}

async fn compare(node: &Node, connection: &Connection) -> Result<()> {
    let other = connection.remote_id();
    let (to, from) = connection.open_bi().await?;
    let mut conversation = Conversation::new(from, to, node.network.traffic_with(other));
    conversation.say(&Message::ShowErrands).await?;
    let Message::Errands(names) = conversation.hear_soon().await? else {
        bail!("it said something out of place");
    };
    if names.is_empty() {
        return Ok(());
    }
    let mut jobs = node.jobs.list();
    jobs.sort_by_key(|job| job.order());
    let mut wanted = node.jobs.keepers.kept_by(other, jobs.iter().map(|job| job.number));
    // What it does not have may be about to arrive, and we say this again then.
    wanted.retain(|name| names.contains(name));
    conversation.say(&Message::KeepErrands(wanted)).await
}

/// Shows a requester which trainings of its own are here. Forgets those that it no longer
/// wants, and puts the others in its order.
pub async fn hear_theirs(
    node: &Node,
    requester: NodeId,
    mut conversation: Conversation,
) -> Result<()> {
    let names = node.errands.names_of(requester);
    conversation.say(&Message::Errands(names.clone())).await?;
    if names.is_empty() {
        return Ok(());
    }
    let Message::KeepErrands(wanted) = conversation.hear_soon().await? else {
        bail!("it said something out of place");
    };
    // Others may have arrived in the meantime, and this says nothing about them.
    for errand in names.iter().filter_map(|name| node.errands.find(requester, name)) {
        match wanted.iter().position(|name| *name == errand.name) {
            Some(place) => errand.comes_after(place as u32),
            None => {
                info!("{} no longer wants {}", node.name_of(requester), errand.name);
                node.errands.forget(&errand).await;
            }
        }
    }
    Ok(())
}
