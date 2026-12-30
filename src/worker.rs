//! Lends this machine: one work unit as the worker sees it.
//!
//! `requester.rs` is the other side of the same conversation.

use std::time::Duration;

use anyhow::{Result, ensure};
use tokio::sync::MutexGuard;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{info, warn};

use crate::job::{Needs, UnitFile, WorkUnit};
use crate::libraries;
use crate::machine::Device;
use crate::net::protocol::{Conversation, Message};
use crate::net::{NodeId, WITH_SCREENS};
use crate::node::Node;
use crate::queue::Turn;
use crate::runner::{MachineInfo, Outcome};
use crate::screen::{Screen, Update};
use crate::store::{OverTheLimit, Reservation};
use crate::text::printable;

/// How long a unit waits for others that are receiving files. After a minute
/// without an answer its requester would give up.
const TIME_TO_WAIT_FOR_FILES: Duration = Duration::from_secs(45);

/// Serves one unit that needs this, from the wait for a turn to its results.
pub async fn serve(
    node: &Node,
    requester: NodeId,
    needs: Needs,
    mut conversation: Conversation,
) -> Result<()> {
    let result = serve_one_unit(node, requester, &needs, &mut conversation).await;
    node.remember_line(requester);
    if let Err(error) = &result {
        // The requester may be gone already, and then there is nobody to tell.
        let _ = conversation.say(&Message::Refuse { reason: format!("{error:#}") }).await;
    }
    result
}

async fn serve_one_unit(
    node: &Node,
    requester: NodeId,
    needs: &Needs,
    conversation: &mut Conversation,
) -> Result<()> {
    let answer = tokio::select! {
        answer = give_turn(node, requester, needs) => answer,
        () = conversation.other_side_left() => return Ok(()),
    };
    let (machine, turn) = match answer {
        Ok(granted) => granted,
        // This is nothing to worry about, and the requester shows the reason.
        Err(reason) => {
            return conversation.say(&Message::Refuse { reason: format!("{reason:#}") }).await;
        }
    };
    let done = tokio::select! {
        // What has just ended is not thrown away.
        biased;
        done = use_turn(node, requester, (machine, turn), needs, conversation) => done?,
        () = node.queue.wait_until_taken_back_from(requester) => {
            info!("stopped a unit of {}: this machine is no longer lent", node.name_of(requester));
            return conversation.say(&Message::TakenBack).await;
        }
    };
    let Some((unit, outcome)) = done else { return Ok(()) };

    conversation.say(&Message::Ended(outcome.clone())).await?;
    if let Outcome::Finished { results, .. } = &outcome {
        // Older files make room for them, and no other unit deletes them before
        // they are sent. If there is no room even so, they are sent all the same.
        let kept = node.store.reserve(results);
        conversation.hand_over(results, &node.store).await?;
        drop(kept);
        if requester != node.id {
            hear_verdict(node, requester, &unit, conversation).await;
        }
    }
    Ok(())
}

/// Waits for the requester's turn. Fails if this machine cannot help it.
async fn give_turn(node: &Node, requester: NodeId, needs: &Needs) -> Result<(MachineInfo, Turn)> {
    let device = node.queue.device_for(requester, needs)?;
    let machine = node.runner.describe(needs, device)?;
    let turn = node.queue.wait_for_turn(requester, needs, &machine).await?;
    Ok((machine, turn))
}

/// Receives a unit and runs it. Returns nothing if the requester leaves before
/// the end. This part of the machine is free again when this is over, or if it
/// is dropped.
async fn use_turn(
    node: &Node,
    requester: NodeId,
    (machine, turn): (MachineInfo, Turn),
    needs: &Needs,
    conversation: &mut Conversation,
) -> Result<Option<(WorkUnit, Outcome)>> {
    let device = machine.device;
    conversation.say(&Message::YourTurn(machine)).await?;
    let Some((unit, _files)) = receive_unit(node, needs, conversation).await? else {
        return Ok(None);
    };
    conversation.say(&Message::Started).await?;
    info!("running {} for {}", name_of(&unit), node.name_of(requester));
    turn.is_for(name_of(&unit));
    let run = run_while_requested(node, requester, &unit, device, conversation);
    let Some(outcome) = run.await? else {
        info!("stopped {}: it is no longer needed", name_of(&unit));
        return Ok(None);
    };
    Ok(Some((unit, outcome)))
}

/// Receives the unit with its files. Returns nothing if there is no room for them
/// now, or if the requester does not use its turn, usually because others have
/// finished the work in the meantime.
async fn receive_unit(
    node: &Node,
    needs: &Needs,
    conversation: &mut Conversation,
) -> Result<Option<(WorkUnit, Reservation)>> {
    let Ok(Message::Run(unit)) = conversation.hear_soon().await else {
        return Ok(None);
    };
    // Our owner decides about libraries, so they cannot come without a word.
    let has_said_it = needs.libraries.is_some() || !libraries::are_among(&unit.files);
    ensure!(unit.needs == *needs && has_said_it, "the unit is not the one announced");
    let files = match node.store.reserve(&unit.files) {
        Err(error) if error.is::<OverTheLimit>() => {
            conversation.say(&Message::NoRoom).await?;
            return Ok(None);
        }
        files => files?,
    };
    let _arrivals = wait_for_arrivals(node, &unit.files).await?;
    conversation.fetch_missing(&unit.files, &node.store).await?;
    Ok(Some((*unit, files)))
}

/// Units that start together often need the same files. So they receive them
/// one after the other, and only the first has anything to receive.
async fn wait_for_arrivals<'a>(
    node: &'a Node,
    needed: &[UnitFile],
) -> Result<Option<MutexGuard<'a, ()>>> {
    if node.store.find_missing(needed).await?.is_empty() {
        return Ok(None);
    }
    Ok(timeout(TIME_TO_WAIT_FOR_FILES, node.store.arrivals.lock()).await.ok())
}

/// Runs the unit and passes on what it prints. Returns nothing if the
/// requester leaves before the end.
async fn run_while_requested(
    node: &Node,
    requester: NodeId,
    unit: &WorkUnit,
    device: Device,
    conversation: &mut Conversation,
) -> Result<Option<Outcome>> {
    let screen = Screen::default();
    let mut reader = screen.read();
    // The unit has a task of its own, which goes on while we speak. Otherwise a
    // requester that does not listen could keep it running past its limits.
    let mut running = JoinSet::new();
    let (runner, copy) = (node.runner.clone(), unit.clone());
    running.spawn(async move { runner.run(&copy, device, &screen).await });
    let outcome = loop {
        tokio::select! {
            Some(outcome) = running.join_next() => break outcome??,
            update = reader.next() => pass_on(node, requester, update, conversation).await?,
            () = conversation.other_side_left() => return Ok(None),
        }
    };
    if let Some(update) = reader.rest() {
        pass_on(node, requester, update, conversation).await?;
    }
    Ok(Some(outcome))
}

/// Tells the requester what is new on the screen of its unit.
async fn pass_on(
    node: &Node,
    requester: NodeId,
    update: Update,
    conversation: &mut Conversation,
) -> Result<()> {
    if requester == node.id || node.network.revision_of(requester) >= WITH_SCREENS {
        return conversation.say(&Message::Screen(update)).await;
    }
    // Earlier versions only know lines that have ended, one at a time.
    let lines = update.lines.iter().map(|line| printable(line));
    for line in lines.filter(|line| !line.is_empty()) {
        conversation.say(&Message::Output(line)).await?;
    }
    Ok(())
}

/// Waits until the requester says whether the results are good. It takes a
/// while if it asks another machine for a second opinion.
async fn hear_verdict(
    node: &Node,
    requester: NodeId,
    unit: &WorkUnit,
    conversation: &mut Conversation,
) {
    let (unit, requester) = (name_of(unit), node.name_of(requester));
    match conversation.hear().await {
        // What counts is the receipt, which `net/receipts.rs` reads.
        Ok(Message::Accept { credits }) => {
            info!("{requester} accepted {unit}: {credits:.0} credits")
        }
        Ok(Message::Refuse { reason }) => {
            warn!("{requester} refused {unit}: {}", printable(&reason));
        }
        _ => info!("{requester} left without a word about {unit}"),
    }
}

fn name_of(unit: &WorkUnit) -> String {
    format!("unit {} of {}", unit.unit, printable(&unit.job))
}
