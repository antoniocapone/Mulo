//! Lends this machine: one work unit as the worker sees it.
//!
//! `requester.rs` is the other side of the same conversation. The unit itself runs in
//! `running.rs`, because it may outlive the conversation: if the requester has left an
//! errand and is out of reach, `errands.rs` goes on without it.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use tokio::sync::MutexGuard;
use tokio::time::timeout;
use tracing::{info, warn};

use crate::gpu_memory;
use crate::job::{Needs, UnitFile, WorkUnit};
use crate::libraries;
use crate::net::protocol::{Conversation, Message};
use crate::net::{self, NodeId, WITH_SCREENS};
use crate::node::Node;
use crate::queue::Turn;
use crate::runner::{MachineInfo, Outcome};
use crate::running::{End, Run};
use crate::screen::Update;
use crate::store::{OverTheLimit, Reservation};
use crate::text::printable;

/// How long a unit waits for others that are receiving files. After a minute
/// without an answer its requester would give up.
const TIME_TO_WAIT_FOR_FILES: Duration = Duration::from_secs(45);
const NOT_AS_ANNOUNCED: &str = "the unit is not the one announced";

/// What a requester thinks of a unit that has run here.
enum Verdict {
    /// Its results are good.
    Accepted,
    /// There are none, and it knows why.
    NothingToSay,
    /// It does not want them, or has left without a word.
    Refused,
}

/// Serves one unit that needs this, from the wait for a turn to its results.
pub async fn serve(
    node: &Arc<Node>,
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
    node: &Arc<Node>,
    requester: NodeId,
    needs: &Needs,
    conversation: &mut Conversation,
) -> Result<()> {
    let answer = tokio::select! {
        answer = give_turn(node, requester, needs) => answer,
        _ = conversation.other_side_left() => return Ok(()),
    };
    let (machine, turn) = match answer {
        Ok(granted) => granted,
        // This is nothing to worry about, and the requester shows the reason.
        Err(reason) => {
            return conversation.say(&Message::Refuse { reason: format!("{reason:#}") }).await;
        }
    };
    let received = tokio::select! {
        received = receive_unit(node, &machine, needs, conversation) => received?,
        () = node.queue.wait_until_taken_back_from(requester) => {
            return conversation.say(&Message::TakenBack).await;
        }
    };
    let Some((unit, files)) = received else { return Ok(()) };
    let run = Run::start(node, requester, &unit, (machine, turn), files);
    let errand = node.errands.begin(node, requester, &unit, Some(&run)).await;
    let result = follow(node, requester, &unit, &run, conversation).await;
    if let Some(errand) = &errand {
        match &result {
            Ok(Verdict::Accepted) => errand.is_known_until(unit.round + 1, node).await,
            Ok(Verdict::NothingToSay) => {}
            Err(error) if net::is_out_of_reach(error) => {
                let name = node.name_of(requester);
                info!("{name} is out of reach: {} goes on without it", unit.describe());
                return Ok(());
            }
            Ok(Verdict::Refused) | Err(_) => node.errands.forget(errand).await,
        }
    }
    result.map(|_| ()).with_context(|| format!("stopped {}", unit.describe()))
}

/// Waits for the requester's turn. Fails if this machine cannot help it.
pub async fn give_turn(
    node: &Node,
    requester: NodeId,
    needs: &Needs,
) -> Result<(MachineInfo, Turn)> {
    let machine = machine_for(node, requester, needs)?;
    let turn = node.queue.wait_for_turn(requester, needs, &machine).await?;
    // Only now, because the unit before this one has given its memory back.
    gpu_memory::check(&node.gauges, &needs.limits, machine.device).await?;
    Ok((machine, turn))
}

/// What this machine is like for units that need this. Fails if it cannot run them now.
pub fn machine_for(node: &Node, requester: NodeId, needs: &Needs) -> Result<MachineInfo> {
    let device = node.queue.device_for(requester, needs)?;
    node.runner.describe(needs, device)
}

/// Receives the unit with its files, for a turn on this machine. Returns nothing if there
/// is no room for them now, or if the requester does not use its turn, usually because
/// others have finished the work in the meantime.
async fn receive_unit(
    node: &Node,
    machine: &MachineInfo,
    needs: &Needs,
    conversation: &mut Conversation,
) -> Result<Option<(WorkUnit, Reservation)>> {
    conversation.say(&Message::YourTurn(machine.clone())).await?;
    let Ok(Message::Run(unit)) = conversation.hear_soon().await else {
        return Ok(None);
    };
    ensure!(unit.needs == *needs, "{NOT_AS_ANNOUNCED}");
    let files = receive_files(node, &unit, &[], conversation).await?;
    Ok(files.map(|files| (*unit, files)))
}

/// Receives the files of a unit. Returns nothing if there is no room for them now, together
/// with these `others`.
pub async fn receive_files(
    node: &Node,
    unit: &WorkUnit,
    others: &[UnitFile],
    conversation: &mut Conversation,
) -> Result<Option<Reservation>> {
    // Our owner decides about libraries, so they cannot come without a word.
    let has_said_it = unit.needs.libraries.is_some() || !libraries::are_among(&unit.files);
    ensure!(has_said_it, "{NOT_AS_ANNOUNCED}");
    let files = match node.store.reserve(&[others, &unit.files].concat()) {
        Err(error) if error.is::<OverTheLimit>() => {
            conversation.say(&Message::NoRoom).await?;
            return Ok(None);
        }
        files => files?,
    };
    let _arrivals = wait_for_arrivals(node, &unit.files).await?;
    conversation.fetch_missing(&unit.files, &node.store).await?;
    Ok(Some(files))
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

/// Tells the requester how its unit goes, gives it the results, and waits until it says
/// whether they are good.
async fn follow(
    node: &Node,
    requester: NodeId,
    unit: &WorkUnit,
    run: &Run,
    conversation: &mut Conversation,
) -> Result<Verdict> {
    conversation.say(&Message::Started).await?;
    let outcome = match show_until_the_end(node, requester, run, conversation).await? {
        Some(End::Over(outcome)) => outcome,
        Some(End::TakenBack) => {
            info!("stopped {}: this machine is no longer lent", unit.describe());
            conversation.say(&Message::TakenBack).await?;
            return Ok(Verdict::NothingToSay);
        }
        Some(End::Broken(reason)) => bail!(reason),
        None => {
            info!("stopped {}: it is no longer needed", unit.describe());
            return Ok(Verdict::Refused);
        }
    };
    conversation.say(&Message::Ended(outcome.clone())).await?;
    let Outcome::Finished { results, .. } = &outcome else { return Ok(Verdict::NothingToSay) };
    // Older files make room for them, and no other unit deletes them before
    // they are sent. If there is no room even so, they are sent all the same.
    let kept = node.store.reserve(results);
    conversation.hand_over(results, &node.store).await?;
    drop(kept);
    if requester == node.id {
        return Ok(Verdict::Accepted);
    }
    hear_verdict(node, requester, unit, conversation).await
}

/// Passes on what a unit prints, until it ends. Returns nothing if the requester leaves
/// before.
pub async fn show_until_the_end(
    node: &Node,
    requester: NodeId,
    run: &Run,
    conversation: &mut Conversation,
) -> Result<Option<End>> {
    let mut reader = run.screen.read();
    let end = loop {
        tokio::select! {
            end = run.wait_for_the_end() => break end,
            update = reader.next() => pass_on(node, requester, update, conversation).await?,
            left = conversation.other_side_left() => return left.map(|()| None),
        }
    };
    if let Some(update) = reader.rest() {
        pass_on(node, requester, update, conversation).await?;
    }
    Ok(Some(end))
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
) -> Result<Verdict> {
    let (name, what) = (node.name_of(requester), unit.describe());
    match conversation.hear().await {
        // What counts is the receipt, which `net/receipts.rs` reads.
        Ok(Message::Accept { credits }) => {
            info!("{name} accepted {what}: {credits:.0} credits");
            return Ok(Verdict::Accepted);
        }
        Ok(Message::Refuse { reason }) => warn!("{name} refused {what}: {}", printable(&reason)),
        Err(error) if net::is_out_of_reach(&error) => return Err(error),
        _ => info!("{name} left without a word about {what}"),
    }
    Ok(Verdict::Refused)
}
