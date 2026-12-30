//! Tells the machines that keep our trainings which ones nobody wants any more.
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

/// Lets another machine forget what we no longer want from it, now and every time that
/// this changes, until the connection ends.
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
    let Message::Errands(mut names) = conversation.hear_soon().await? else {
        bail!("it said something out of place");
    };
    let wanted = node.jobs.keepers.kept_by(other);
    names.retain(|name| !wanted.contains(name));
    if !names.is_empty() {
        conversation.say(&Message::Forget(names)).await?;
    }
    Ok(())
}

/// Shows a requester which trainings of its own are here, and forgets those that it no
/// longer wants.
pub async fn hear_theirs(
    node: &Node,
    requester: NodeId,
    mut conversation: Conversation,
) -> Result<()> {
    let names = node.errands.names_of(requester);
    conversation.say(&Message::Errands(names)).await?;
    // If it wants them all, it leaves without a word.
    let Ok(Message::Forget(names)) = conversation.hear_soon().await else { return Ok(()) };
    for errand in names.iter().filter_map(|name| node.errands.find(requester, name)) {
        info!("{} no longer wants {}", node.name_of(requester), errand.name);
        node.errands.forget(&errand).await;
    }
    Ok(())
}
