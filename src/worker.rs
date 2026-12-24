//! Lends this machine: one work unit as the worker sees it.
//!
//! `requester.rs` is the other side of the same conversation.

use anyhow::{Result, bail, ensure};
use tokio::sync::mpsc;
use tracing::info;

use crate::job::{Limits, WorkUnit};
use crate::machine::Device;
use crate::net::NodeId;
use crate::net::protocol::{Conversation, Message};
use crate::node::Node;
use crate::runner::{MachineInfo, Outcome};

/// Serves one unit, from the request for a turn to its results.
pub async fn serve(node: &Node, requester: NodeId, mut conversation: Conversation) -> Result<()> {
    let result = serve_one_unit(node, requester, &mut conversation).await;
    if let Err(error) = &result {
        // The requester may be gone already, and then there is nobody to tell.
        let _ = conversation.say(&Message::Refuse { reason: format!("{error:#}") }).await;
    }
    result
}

async fn serve_one_unit(
    node: &Node,
    requester: NodeId,
    conversation: &mut Conversation,
) -> Result<()> {
    let Message::AskForTurn { image, limits } = conversation.hear().await? else {
        bail!("it expected to be asked for a turn");
    };
    let machine = describe_machine(node, &image, &limits)?;

    let turn = tokio::select! {
        turn = node.queue.wait_for_turn(requester, &limits) => turn?,
        () = conversation.other_side_left() => return Ok(()),
    };
    conversation.say(&Message::YourTurn(machine)).await?;
    let Ok(Message::Run(unit)) = conversation.hear().await else {
        // The work was finished by others in the meantime.
        return Ok(());
    };
    ensure!(unit.image == image && unit.limits == limits, "the unit is not the one announced");

    let _kept = node.store.reserve(&unit.files)?;
    conversation.fetch_missing(&unit.files, &node.store).await?;
    info!("running unit {} of {} for {}", unit.unit, unit.job, node.name_of(requester));
    let Some(outcome) = run_while_requested(node, &unit, turn.device, conversation).await? else {
        info!("stopped unit {} of {}: it is no longer needed", unit.unit, unit.job);
        return Ok(());
    };
    drop(turn);

    conversation.say(&Message::Ended(outcome.clone())).await?;
    if let Outcome::Finished { results, .. } = &outcome {
        conversation.hand_over(results, &node.store).await?;
    }
    Ok(())
}

fn describe_machine(node: &Node, image: &str, limits: &Limits) -> Result<MachineInfo> {
    let device = node.queue.device_for(limits)?;
    node.runner.describe(image, device, limits.cpus)
}

/// Runs the unit and passes on what it prints. Returns nothing if the
/// requester leaves before the end.
async fn run_while_requested(
    node: &Node,
    unit: &WorkUnit,
    device: Device,
    conversation: &mut Conversation,
) -> Result<Option<Outcome>> {
    let (output, mut lines) = mpsc::channel(100);
    let mut running = node.runner.run(unit, device, output);
    let outcome = loop {
        tokio::select! {
            outcome = &mut running => break outcome?,
            Some(line) = lines.recv() => conversation.say(&Message::Output(line)).await?,
            () = conversation.other_side_left() => return Ok(None),
        }
    };
    while let Ok(line) = lines.try_recv() {
        conversation.say(&Message::Output(line)).await?;
    }
    Ok(Some(outcome))
}
