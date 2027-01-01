//! Leaves a job with a machine before its turn comes there.
//!
//! A training may have to wait for hours until a machine has time for it. In the meantime
//! its files can already travel. So it starts sooner, and if we are away by then, the
//! machine does it by itself. `errands.rs` says how.

use std::future::pending;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};
use tracing::info;

use crate::errands::Instructions;
use crate::job::WorkUnit;
use crate::jobs::Job;
use crate::net::protocol::{Conversation, Message, NoRoom, TakenBack, instead_of_an_answer};
use crate::net::{self, NodeId};
use crate::node::Node;
use crate::saving::ResultsFolder;
use crate::units::Units;
use crate::worker;

/// Most trainings start at once, and others change their place before they do. They are not
/// worth the trouble.
const TIME_TO_SETTLE: Duration = Duration::from_secs(2);
/// If a machine cannot take a training now, it may have room for it later.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(60);

/// Lets a training of ours travel to the machine where it waits.
pub struct Entrusting {
    node: Arc<Node>,
    job: Arc<Job>,
    /// Where the training waits, and when to leave it there.
    place: Option<(NodeId, Instant)>,
    /// Has a task while it is on its way.
    sending: JoinSet<Result<()>>,
    /// Why it was not possible, if our owner knows it already.
    problem: Option<String>,
}

impl Entrusting {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Entrusting {
        Entrusting { node, job, place: None, sending: JoinSet::new(), problem: None }
    }

    /// The training waits for its turn on this machine, and these are its next units. If the
    /// machine is missing, it does not wait, or there is no need to leave it anywhere.
    pub fn wait_on(
        &mut self,
        worker: Option<NodeId>,
        units: &Units,
        results: &ResultsFolder,
    ) -> Result<()> {
        if self.place.map(|(place, _)| place) != worker {
            self.stop_sending()?;
            self.place = worker.map(|worker| (worker, Instant::now() + TIME_TO_SETTLE));
        }
        let Some((worker, time)) = self.place else { return Ok(()) };
        if self.is_sending() || Instant::now() < time {
            return Ok(());
        }
        // This comes first. Otherwise the machine could ask whether we still want it, and
        // hear that we do not know it.
        self.node.jobs.keepers.entrust(self.job.number, worker, units.name())?;
        let errand = Some(instructions_for(&self.node, &self.job, results)?);
        let unit = WorkUnit { errand, ..units.unit(0) };
        self.sending.spawn(leave(self.node.clone(), worker, unit));
        Ok(())
    }

    fn stop_sending(&mut self) -> Result<()> {
        let was_sending = !mem::take(&mut self.sending).is_empty();
        // If the machine has left before the training was there, nobody has to wait for it.
        let has_left = |(place, _)| self.node.network.has_hung_up(place);
        if was_sending && self.place.is_some_and(has_left) {
            self.node.jobs.keepers.dismiss(self.job.number)?;
        }
        Ok(())
    }

    /// Whether the training is on its way.
    pub fn is_sending(&self) -> bool {
        !self.sending.is_empty()
    }

    /// Waits until it is time to leave the training, or until it has arrived. Then this
    /// returns the machine that has it.
    pub async fn wait_for_news(&mut self) -> Result<Option<NodeId>> {
        let Some((worker, time)) = self.place else { return pending().await };
        let Some(end) = self.sending.join_next().await else {
            sleep_until(time).await;
            return Ok(None);
        };
        self.node.remember_line(worker);
        let keepers = &self.node.jobs.keepers;
        let Err(error) = end? else {
            keepers.is_ready(self.job.number);
            return Ok(Some(worker));
        };
        keepers.dismiss(self.job.number)?;
        self.place = Some((worker, Instant::now() + TIME_TO_TRY_AGAIN));
        self.explain(worker, &error);
        Ok(None)
    }

    /// Tells our owner why the machine cannot do the training by itself, but only once.
    fn explain(&mut self, worker: NodeId, error: &anyhow::Error) {
        let reason = reason_in_words(error);
        if reason.is_some() && self.problem != reason {
            explain(&self.node, &self.job, worker, reason.as_deref());
            self.problem = reason;
        }
    }
}

/// Why a machine did not take a job. Missing if the job has other problems than this one,
/// and says so.
pub fn reason_in_words(error: &anyhow::Error) -> Option<String> {
    let has_left = net::is_out_of_reach(error) || net::means_goodbye(error);
    if has_left || error.is::<TakenBack>() {
        return None;
    }
    let has_no_room = error.is::<NoRoom>();
    Some(if has_no_room { "it has no room for its files yet".into() } else { format!("{error:#}") })
}

pub fn explain(node: &Node, job: &Job, worker: NodeId, reason: Option<&str>) {
    let (name, reason) = (node.name_of(worker), reason.unwrap_or_default());
    job.progress.tell(format!("{name} cannot begin this job without us: {reason}"));
}

/// How a whole job goes on if we are away.
pub fn instructions_for(node: &Node, job: &Job, results: &ResultsFolder) -> Result<Instructions> {
    let is_awaited = node.jobs.is_awaited(job.number);
    let best = if is_awaited { results.best_state()? } else { None };
    Ok(Instructions::of(job, best))
}

/// Gives a machine all that it needs to do a job by itself, from this unit on.
pub async fn leave(node: Arc<Node>, worker: NodeId, unit: WorkUnit) -> Result<()> {
    let mut conversation = node.talk_to(worker).await?;
    conversation.say(&Message::LeaveErrand(Box::new(unit.clone()))).await?;
    conversation.hand_over(&unit.files_to_bring(), &node.store).await?;
    match conversation.hear_soon().await? {
        Message::ErrandKept => Ok(()),
        other => Err(instead_of_an_answer(other)),
    }
}

/// Takes a training that has to wait for its turn here.
pub async fn receive(
    node: &Arc<Node>,
    requester: NodeId,
    unit: WorkUnit,
    mut conversation: Conversation,
) -> Result<()> {
    let received = tokio::select! {
        received = receive_files(node, requester, &unit, &mut conversation) => received,
        () = node.queue.wait_until_taken_back_from(requester) => {
            return conversation.say(&Message::TakenBack).await;
        }
    };
    let answer = match received {
        Ok(true) => Message::ErrandKept,
        Ok(false) => return Ok(()),
        Err(error) => Message::Refuse { reason: format!("{error:#}") },
    };
    if matches!(answer, Message::ErrandKept) {
        info!("{} has left {} here", node.name_of(requester), unit.describe());
    }
    conversation.say(&answer).await
}

/// Returns false if there is no room for its files.
async fn receive_files(
    node: &Arc<Node>,
    requester: NodeId,
    unit: &WorkUnit,
    conversation: &mut Conversation,
) -> Result<bool> {
    node.errands.check(node, requester, unit)?;
    worker::machine_for(node, requester, &unit.needs)?;
    // It waits, so it must not take the room of those that are running, or come first.
    let others = node.errands.files_to_come();
    let kept = worker::receive_files(node, unit, &others, conversation).await?;
    if kept.is_some() {
        node.errands.wait_for_turn(node, requester, unit).await?;
    }
    Ok(kept.is_some())
}
