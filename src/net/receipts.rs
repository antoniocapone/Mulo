//! Shows our receipts to the nodes that we trust, and reads theirs.
//!
//! This is how a node finds out what others have done for its friends.
//! `receipt.rs` explains how it can tell that nothing is missing.

use anyhow::{Result, anyhow};
use iroh::endpoint::Connection;
use tracing::warn;

use super::protocol::{Conversation, Message};
use crate::ledger::receipts::MOST_AT_ONCE;
use crate::node::Node;

/// Shows our receipts after this number, and then every new one, for as long as
/// the other node wants to know.
pub async fn show_ours(node: &Node, mut after: u32, mut conversation: Conversation) -> Result<()> {
    let mut news = node.ledger.news();
    loop {
        news.mark_unchanged();
        let (numbers, receipts): (Vec<u32>, Vec<_>) =
            node.ledger.our_receipts(after)?.into_iter().unzip();
        let are_all = receipts.len() < MOST_AT_ONCE;
        after = numbers.last().copied().unwrap_or(after);
        conversation.say(&Message::Receipts(receipts)).await?;
        if are_all {
            tokio::select! {
                Ok(()) = news.changed() => {}
                () = conversation.other_side_left() => return Ok(()),
            }
        }
    }
}

/// Reads the receipts of the other node, and then every new one, until the
/// connection ends or they make no sense.
pub async fn read_theirs(node: &Node, connection: &Connection) -> Result<()> {
    let other = connection.remote_id();
    let (to, from) = connection.open_bi().await?;
    let mut conversation = Conversation::new(from, to, node.network.traffic_with(other));
    // We ask for the last one again, to see whether it is still the same.
    let known = node.ledger.receipts_read_from(other)?;
    conversation.say(&Message::ShowReceipts { after: known.saturating_sub(1) }).await?;
    let mut may_be_empty = known == 0;
    while let Message::Receipts(receipts) = conversation.hear().await? {
        let read = if receipts.is_empty() && !may_be_empty {
            Err(anyhow!("there are fewer than before"))
        } else {
            node.ledger.read_receipts(other, &receipts)
        };
        may_be_empty = true;
        if let Err(error) = read {
            let why = format!("{error:#}");
            warn!("the receipts of {} make no sense: {why}", node.name_of(other));
            return node.ledger.doubt(other, &why);
        }
    }
    Ok(())
}
