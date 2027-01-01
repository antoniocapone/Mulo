//! Finds out what a machine that keeps one of our jobs has done while we were away.
//!
//! Nobody else may go on with the job before we know. So we wait until that machine is
//! here, and `collecting.rs` brings what it has. If it does not come back, or what it has is
//! of no use, the job goes on without it.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::time::{Instant, sleep, sleep_until};

use crate::collecting::{self, Collected, Collector};
use crate::jobs::Job;
use crate::keepers::Keeper;
use crate::net;
use crate::node::Node;
use crate::quantity::TimeSpan;
use crate::reporter::Reporter;
use crate::scheduler::Scheduler;
use crate::store::FileHash;
use crate::units::Units;

/// If a machine that has our job does not come back in this time, we say what we are
/// waiting for.
const TIME_TO_EXPLAIN: Duration = Duration::from_secs(5);
/// A connection that has just broken may still seem to be there for a moment.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_millis(300);

pub struct CatchingUp<'a> {
    pub node: &'a Arc<Node>,
    pub job: &'a Arc<Job>,
    pub scheduler: &'a mut Scheduler,
    /// The next ones, if nobody has gone on with the job.
    pub units: &'a Units,
    /// How many rounds are done as far as we know, or how many independent units.
    pub done: u32,
    /// Says which files the job has begun with.
    pub first_files: FileHash,
    /// The report on a round that was running when we lost sight of its machine.
    pub halfway: &'a mut Option<Reporter>,
}

/// What there is to do after we have asked.
pub enum News {
    /// Nobody has gone on with the job, so the next round is for us to hand out.
    Nothing,
    /// We do not know yet.
    AskAgain,
    /// The keeper has done these rounds. It may be doing one more, so we ask again after
    /// this.
    Rounds(Keeper, Collected),
}

impl CatchingUp<'_> {
    /// If the machine that keeps the job may have gone on without us, asks what it has done.
    pub async fn ask(&mut self) -> Result<News> {
        let (keepers, job, this_job) = (&self.node.jobs.keepers, self.job.number, self.job.clone());
        let Some(keeper) = keepers.ahead_with(job, &self.node.network) else {
            return Ok(News::Nothing);
        };
        if !self.job.may_run_on(keeper.worker) {
            self.do_without(&keeper, "you want it elsewhere")?;
            return Ok(News::Nothing);
        }
        if !self.wait_for(&keeper).await {
            // If it comes back in time, we hear about this round from the beginning.
            *self.halfway = None;
            keepers.give_up(job);
            return Ok(News::Nothing);
        }
        let is_whole = self.job.manifest.is_whole();
        if is_whole {
            self.scheduler.take_seat_on(keeper.worker, self.units).await;
        }
        let asked_at = Instant::now();
        let collected = tokio::select! {
            collected = self.collect(&keeper) => Some(collected),
            () = this_job.wait_until_left_out(keeper.worker) => None,
        };
        self.job.progress.show_nothing_running();
        match collected {
            None => Ok(News::AskAgain),
            Some(Ok(Some(collected))) => Ok(News::Rounds(keeper, collected)),
            Some(Ok(None)) => {
                if is_whole && self.done == 0 {
                    // It has only waited there, so it may still begin elsewhere.
                    self.scheduler.give_up_seat();
                }
                keepers.is_known(job, asked_at);
                Ok(News::Nothing)
            }
            Some(Err(error)) if net::is_out_of_reach(&error) => {
                sleep(TIME_TO_TRY_AGAIN).await;
                Ok(News::AskAgain)
            }
            Some(Err(error)) if collecting::is_our_fault(&error) => {
                Err(error).with_context(|| self.cannot_save(&keeper))
            }
            Some(Err(error)) => {
                self.do_without(&keeper, &format!("{error:#}"))?;
                Ok(News::Nothing)
            }
        }
    }

    async fn collect(&mut self, keeper: &Keeper) -> Result<Option<Collected>> {
        let conversation = self.node.network.talk_to(keeper.worker).await?;
        let mut collector = Collector {
            node: self.node,
            job: self.job,
            keeper,
            results: &self.scheduler.results,
            first_files: self.first_files,
            halfway: self.halfway,
        };
        collector.collect(self.done, conversation).await
    }

    /// What to tell our owner if this computer is to blame, for example because its disk is
    /// full.
    pub fn cannot_save(&self, keeper: &Keeper) -> String {
        format!(
            "cannot save what {} has done without us. It is still there: correct this, and run \
             \"mulo resume {}\"",
            self.node.name_of(keeper.worker),
            self.job.number
        )
    }

    /// Waits until the machine that keeps the job is here. Returns false if the job goes on
    /// without it.
    async fn wait_for(&self, keeper: &Keeper) -> bool {
        let (network, worker) = (&self.node.network, keeper.worker);
        let is_here = network.connected().contains(&worker);
        if is_here || keeper.is_given_up {
            return is_here;
        }
        let is_the_only_one = || self.job.only_on() == BTreeSet::from([worker]);
        let (name, time) = (self.node.name_of(worker), network.time_to_come_back());
        let (mut choices, mut keepers) = (self.job.choices(), self.node.jobs.keepers.changes());
        let time_to_explain = Instant::now() + TIME_TO_EXPLAIN;
        let time_to_decide = Instant::now() + time.saturating_sub(network.time_without(worker));
        let (mut has_explained, mut has_decided) = (false, false);
        let is_back = loop {
            tokio::select! {
                () = network.wait_until_connected(worker) => break true,
                // Our owner has just said where the job may go. If that is not only there,
                // they do not want to wait.
                Ok(()) = choices.changed() => if !is_the_only_one() { break false },
                Ok(()) = keepers.changed() => {
                    if self.node.jobs.keepers.of(self.job.number).is_none() {
                        break false;
                    }
                }
                () = sleep_until(time_to_explain), if !has_explained => {
                    has_explained = true;
                    self.explain_the_wait(&name);
                }
                () = sleep_until(time_to_decide), if !has_decided => {
                    has_decided = true;
                    if network.has_left_us(worker) && !is_the_only_one() {
                        self.tell(format!(
                            "{name} has been out of reach for {}, so other machines may go on \
                             from {}",
                            TimeSpan(time.as_secs()).in_words(), self.next()
                        ));
                        break false;
                    }
                }
            }
        };
        self.job.progress.show_waiting_for(None);
        is_back
    }

    fn explain_the_wait(&self, name: &str) {
        let what = format!("{name}, which can go on by itself");
        self.job.progress.show_waiting_for(Some(what));
        self.job.progress.show_expected_end(None);
        self.tell(format!(
            "waiting for {name}: it can go on with this job by itself. To go on elsewhere from \
             {}, run \"mulo move {} --anywhere\"",
            self.next(),
            self.job.number
        ));
    }

    /// Nothing that a machine may have done without us counts, for this reason.
    pub fn do_without(&mut self, keeper: &Keeper, reason: &str) -> Result<()> {
        self.tell(format!(
            "this job goes on from {}, without what {} may have done by itself: {reason}",
            self.next(),
            self.node.name_of(keeper.worker)
        ));
        *self.halfway = None;
        self.node.jobs.keepers.dismiss(self.job.number)
    }

    /// The first that is not done, as in `round 3`.
    fn next(&self) -> String {
        self.job.manifest.describe_part(self.done)
    }

    fn tell(&self, line: String) {
        self.job.progress.tell(line);
    }
}
