//! What a machine could do for a unit, before anyone sends it there.
//!
//! A training that stays on one machine should begin on the right one, so its
//! requester asks all of them first. Whoever answers promises nothing: a unit that
//! comes waits for its turn like any other.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::gpu_memory;
use crate::job::Needs;
use crate::net::NodeId;
use crate::net::protocol::{Conversation, Message, instead_of_an_answer};
use crate::node::Node;
use crate::quantity::Size;
use crate::requester::Answer;
use crate::runner::MachineInfo;
use crate::text::printable;

/// How long a machine may take to answer. It may be busy.
const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// The part of the machine that would run the unit.
    pub machine: MachineInfo,
    /// How much of the time it would work for the requester, from 0 to 1. It is
    /// less than 1 if others want the machine too.
    pub share: f64,
    /// All that the machine lends, which says how many units fit there together.
    pub cpus: u32,
    pub memory: Size,
}

impl Offer {
    /// Fails if a machine says something absurd about itself.
    fn check(&self) -> Result<()> {
        let is_possible = (0.0..=1.0).contains(&self.share);
        ensure!(is_possible, "it says that our share of its time is {}", self.share);
        self.machine.check()
    }
}

/// Tells another node what this machine could do for a unit that needs this.
pub async fn show_ours(
    node: &Node,
    requester: NodeId,
    needs: &Needs,
    mut conversation: Conversation,
) -> Result<()> {
    let answer = match offer(node, requester, needs).await {
        Ok(offer) => Message::Offer(offer),
        Err(reason) => Message::Refuse { reason: format!("{reason:#}") },
    };
    conversation.say(&answer).await
}

async fn offer(node: &Node, requester: NodeId, needs: &Needs) -> Result<Offer> {
    let device = node.queue.device_for(requester, needs)?;
    let machine = node.runner.describe(needs, device)?;
    // If one of our units is there now, its memory will be free when it ends.
    if node.queue.has_room_now(&needs.limits, device) {
        gpu_memory::check(&node.gauges, &needs.limits, device).await?;
    }
    let share = node.queue.share_for(requester, &needs.limits, device);
    let lent = node.queue.lent();
    Ok(Offer { machine, share, cpus: lent.cpus, memory: lent.memory })
}

/// Asks a machine what it could do for a unit that needs this. If its version of Mulo
/// is too old to say, there is no offer.
pub async fn ask(
    node: &Arc<Node>,
    machine: NodeId,
    needs: &Needs,
) -> Result<Answer<Option<Offer>>> {
    let ask = async {
        if machine != node.id && !node.network.knows_our_questions(machine).await {
            return Ok(Answer::Yes(None));
        }
        if let Some(why) = gpu_memory::is_not_understood(node, machine, &needs.limits).await {
            return Ok(Answer::No(why));
        }
        let mut conversation = node.talk_to(machine).await?;
        conversation.say(&Message::AskForOffer(needs.clone())).await?;
        match conversation.hear().await? {
            Message::Offer(offer) => {
                offer.check()?;
                Ok(Answer::Yes(Some(offer)))
            }
            Message::Refuse { reason } => Ok(Answer::No(printable(&reason))),
            other => Err(instead_of_an_answer(other)),
        }
    };
    timeout(PATIENCE, ask).await.context("it does not answer")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Device;

    /// Whoever chooses a machine by what it says should at least be able to compare
    /// it with others.
    #[test]
    fn nobody_can_offer_an_absurd_share_or_speed() {
        let is_accepted = |share, speed| {
            let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed };
            Offer { machine, share, cpus: 4, memory: Size::gigabytes(8) }.check().is_ok()
        };
        for share in [0.0, 0.3, 1.0] {
            assert!(is_accepted(share, 1000.0), "{share}");
        }
        for share in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert!(!is_accepted(share, 1000.0), "{share}");
        }
        for speed in [0.0, -1.0, f64::NAN, 1e308] {
            assert!(!is_accepted(1.0, speed), "{speed}");
        }
    }
}
