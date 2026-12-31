//! Brings back what a machine has done of a training while its requester was away.
//!
//! `errands.rs` is how that machine goes on by itself. When the two meet again, the
//! requester asks for all the rounds that it does not have, and follows the one that is
//! still running. The machine keeps them until the requester says that they are good, and
//! by then it has them on its own disk. So whatever happens in between, nothing is lost.

use std::io::{self, ErrorKind};
use std::slice;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use tokio::time::timeout;
use tracing::{info, warn};

use crate::audit::Opinion;
use crate::errands::{Found, RoundDone};
use crate::jobs::Job;
use crate::keepers::Keeper;
use crate::machine::Device;
use crate::net::NodeId;
use crate::net::protocol::{Conversation, Message, instead_of_an_answer};
use crate::node::Node;
use crate::progress::UnitState;
use crate::reporter::Reporter;
use crate::requester::{self, DELAYS, News};
use crate::runner::Took;
use crate::saving::ResultsFolder;
use crate::screen::Update;
use crate::store::OverTheLimit;
use crate::text::printable;
use crate::worker;

/// Far more than a screen can hold, however strange its letters are.
const MOST_PRINTED: u64 = 16 << 20;

/// Gives a requester that is back all that was done here of its training, from this round
/// on.
pub async fn give(
    node: &Node,
    requester: NodeId,
    job: &str,
    from: u32,
    mut conversation: Conversation,
) -> Result<()> {
    let result = give_rounds(node, requester, job, from, &mut conversation).await;
    if let Err(error) = &result {
        // The requester may be gone again, and then there is nobody to tell.
        let _ = conversation.say(&Message::Refuse { reason: format!("{error:#}") }).await;
    }
    result
}

async fn give_rounds(
    node: &Node,
    requester: NodeId,
    job: &str,
    from: u32,
    conversation: &mut Conversation,
) -> Result<()> {
    let errand = node.errands.find(requester, job).context("it no longer has this job")?;
    // Whoever asks for this round has all those before it.
    errand.is_known_until(from, node).await;
    let (rounds, problem) = loop {
        match errand.since(from)? {
            Found::Done { rounds, problem } => break (rounds, problem),
            Found::Running(round, run) => {
                let machine = run.machine.clone();
                conversation.say(&Message::StillRunning { round, machine }).await?;
                let end = worker::show_until_the_end(node, requester, &run, conversation).await?;
                if end.is_none() {
                    return Ok(());
                }
                errand.wait_until_noted(&run).await;
            }
        }
    };
    conversation.say(&Message::Rounds { done: rounds.clone(), problem }).await?;
    let Some(last) = rounds.last() else { return Ok(()) };
    for round in &rounds {
        conversation.hand_over(&round.results, &node.store).await?;
        conversation.hand_over(slice::from_ref(&round.printed), &node.store).await?;
    }
    let name = node.name_of(requester);
    match conversation.hear().await? {
        Message::Accept { credits } => {
            info!("{name} accepted {} rounds of {job}: {credits:.0} credits", rounds.len());
            errand.is_known_until(last.round + 1, node).await;
        }
        Message::Refuse { reason } => {
            warn!("{name} refused what was done of {job} without it: {}", printable(&reason));
            node.errands.forget(&errand).await;
        }
        _ => bail!("it said something out of place"),
    }
    Ok(())
}

/// Collects a training from the machine that keeps it.
pub struct Collector<'a> {
    pub node: &'a Arc<Node>,
    pub job: &'a Arc<Job>,
    pub keeper: &'a Keeper,
    pub results: &'a ResultsFolder,
    /// The report on a round that is running there, or was when we lost sight of it.
    pub halfway: &'a mut Option<Reporter>,
}

/// The rounds that a machine has done by itself. What they have left is in the folder of
/// the job, but nobody has said yet that it is good.
pub struct Collected {
    /// One after the other, with the number of each.
    pub rounds: Vec<(u32, Opinion)>,
    conversation: Conversation,
}

impl Collector<'_> {
    /// Takes all rounds from this one on, in a conversation with the keeper. If one is
    /// running, waits for its end. Returns nothing if there are none.
    pub async fn collect(
        &mut self,
        from: u32,
        mut conversation: Conversation,
    ) -> Result<Option<Collected>> {
        let job = self.keeper.name.clone();
        conversation.say(&Message::Collect { job, from }).await?;
        let limits = &self.job.manifest.limits;
        let time = limits.timeout.as_duration() + DELAYS;
        let (done, problem) = timeout(time, self.follow(from, &mut conversation))
            .await
            .context("it took much longer than allowed")??;
        // If there are rounds too, we ask again after them, and hear the same then.
        if let Some(problem) = problem.filter(|_| done.is_empty()) {
            let name = self.node.name_of(self.keeper.worker);
            let problem = printable(&problem);
            self.job.progress.tell(format!("{name} could not do more by itself: {problem}"));
            self.node.jobs.keepers.has_stopped(self.job.number);
        }

        let in_order = (from..self.job.manifest.rounds()).take(done.len());
        ensure!(
            done.iter().map(|round| round.round).eq(in_order),
            "it says that it has done other rounds than those that are missing"
        );
        // Nobody can have worked for longer than it had the job.
        let mut time_left = self.keeper.longest_work().as_secs_f64();
        let mut rounds = Vec::new();
        for round in done {
            let seconds =
                round.took.seconds.min(time_left).min(limits.timeout.as_duration().as_secs_f64());
            let (number, opinion) = self.receive(round, seconds, &mut conversation).await?;
            time_left -= opinion.delivery.took.seconds;
            rounds.push((number, opinion));
        }
        Ok((!rounds.is_empty()).then_some(Collected { rounds, conversation }))
    }

    /// Follows the round that is running, until the machine says what it has done.
    async fn follow(
        &mut self,
        from: u32,
        conversation: &mut Conversation,
    ) -> Result<(Vec<RoundDone>, Option<String>)> {
        let missing = from..self.job.manifest.rounds();
        loop {
            match conversation.hear().await? {
                Message::StillRunning { round, machine } => {
                    ensure!(missing.contains(&round), "nobody needs round {round}");
                    let mut reporter = self.reporter(round, machine.device, "still running");
                    reporter.hear(News::Started);
                    *self.halfway = Some(reporter);
                    self.show_as_running(round);
                    self.node.jobs.keepers.is_ready(self.job.number);
                }
                // The worker may be anyone: never trust what it wants to show.
                Message::Screen(update) => {
                    if let Some(reporter) = self.halfway {
                        reporter.hear(News::Printed(update.made_safe()));
                    }
                }
                Message::Rounds { done, problem } => return Ok((done, problem)),
                other => return Err(instead_of_an_answer(other)),
            }
        }
    }

    /// Brings here what a round has left, and saves it with the results of the job.
    async fn receive(
        &mut self,
        done: RoundDone,
        seconds: f64,
        conversation: &mut Conversation,
    ) -> Result<(u32, Opinion)> {
        let RoundDone { round, machine, results, took, printed } = done;
        machine.check()?;
        ensure!(printed.size <= MOST_PRINTED, "it says that a round has printed too much");
        self.show_as_running(round);
        let mut reporter = self.reporter(round, machine.device, "done without us");
        reporter.hear(News::Started);

        let (store, limits) = (&self.node.store, &self.job.manifest.limits);
        let took = (&machine, Took { seconds, ..took });
        let tell = |news| reporter.hear(news);
        let delivery = requester::receive(results, took, limits, store, conversation, tell).await?;
        let _kept = store.reserve(slice::from_ref(&printed))?;
        conversation.fetch_missing(slice::from_ref(&printed), store).await?;
        let screen: Update = serde_json::from_slice(&store.read(printed.hash)?)?;
        reporter.hear(News::Printed(screen.made_safe()));

        let has_state = self.job.manifest.state().is_some_and(|name| delivery.find(name).is_some());
        let mut opinion = Opinion { worker: self.keeper.worker, delivery };
        self.results.save(round, 0, &opinion)?;
        if !has_state {
            // There may be hundreds of rounds, and the store needs no second copy of them.
            opinion.delivery.leave_the_store();
        }
        Ok((round, opinion))
    }

    /// The report on this round goes on where it was, if we have seen a part of it.
    fn reporter(&mut self, round: u32, device: Device, what: &str) -> Reporter {
        let worker = self.keeper.worker;
        let halfway = self.halfway.take().filter(|reporter| reporter.is_about(round, worker));
        halfway.unwrap_or_else(|| {
            Reporter::new(self.node, self.job.clone(), (round, 0), (worker, device), what)
        })
    }

    fn show_as_running(&self, round: u32) {
        self.job.progress.show_units(round, vec![UnitState::RunningOn(self.keeper.worker)]);
    }
}

impl Collected {
    /// Tells the machine that all of this is good, and what it is worth.
    pub async fn accept(mut self, credits: f64) {
        // If it is gone again, it will read our receipt another time.
        let _ = self.conversation.say(&Message::Accept { credits }).await;
    }

    /// Tells the machine that we cannot use this. An honest owner will want to know why.
    pub async fn refuse(mut self, reason: String) {
        let _ = self.conversation.say(&Message::Refuse { reason }).await;
    }
}

/// Whether something has gone wrong because of this computer, such as a full disk. Then the
/// other one is not to blame, and still has what it has done.
pub fn is_our_fault(error: &anyhow::Error) -> bool {
    let is_about_our_disk = |error: &io::Error| {
        matches!(
            error.kind(),
            ErrorKind::StorageFull
                | ErrorKind::QuotaExceeded
                | ErrorKind::PermissionDenied
                | ErrorKind::ReadOnlyFilesystem
                | ErrorKind::NotFound
        )
    };
    let mut causes = error.chain().filter_map(|cause| cause.downcast_ref());
    error.is::<OverTheLimit>() || causes.any(is_about_our_disk)
}
