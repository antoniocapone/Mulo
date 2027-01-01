//! Which machines go on with our jobs while we are away.
//!
//! Whoever gets a round of a training also gets the instructions for those that follow. And
//! `entrusting.rs` leaves them where a training waits for its turn. So that machine keeps
//! the training: it can go on by itself if we are switched off, asleep, or without a
//! network. The diary says who has which one. So even a node that has just started knows
//! whom to ask how far it has got.

use std::collections::BTreeMap;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::diary::Diary;
use crate::ledger::TrustedNode;
use crate::net::{Network, NodeId};

/// A machine that keeps one of our trainings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keeper {
    pub worker: NodeId,
    /// What it calls the training.
    pub name: String,
    /// When it got its first round, or was about to.
    pub since: DateTime<Utc>,
    /// It has got the job before all inputs were there, because it makes the others itself.
    /// So they may turn out to be different from ours.
    #[serde(default)]
    pub makes_inputs: bool,
    /// Whether it has all that it needs to go on by itself.
    #[serde(skip)]
    pub is_ready: bool,
    /// When we last knew all that it had done. Missing if we have lost sight of it since
    /// then, or if this node has started again.
    #[serde(skip)]
    pub known_at: Option<Instant>,
    /// It has been away for so long that others may go on with the job. But if it is back
    /// before anyone does, what it has done still counts.
    #[serde(skip)]
    pub is_given_up: bool,
}

/// The keepers of all jobs, by the number of the job.
pub struct Keepers {
    list: watch::Sender<BTreeMap<u32, Keeper>>,
    diary: Arc<Diary>,
}

impl Keepers {
    /// Finds in the diary who kept these jobs when the node stopped.
    pub fn read(diary: Arc<Diary>, jobs: impl IntoIterator<Item = u32>) -> Result<Keepers> {
        let mut list = BTreeMap::new();
        for job in jobs {
            list.extend(diary.keeper_of(job)?.map(|keeper| (job, keeper)));
        }
        Ok(Keepers { list: watch::Sender::new(list), diary })
    }

    pub fn of(&self, job: u32) -> Option<Keeper> {
        self.list.borrow().get(&job).cloned()
    }

    /// The keeper of a job, if it may have gone on without us since we last heard from it.
    pub fn ahead_with(&self, job: u32, network: &Network) -> Option<Keeper> {
        let is_followed = |keeper: &Keeper| {
            keeper.known_at.is_some_and(|time| !network.was_lost_since(keeper.worker, time))
        };
        self.of(job).filter(|keeper| !is_followed(keeper))
    }

    /// A machine is about to get a round of a job, and calls it by this name. From now on it
    /// keeps the job, and nobody else does.
    pub fn entrust(&self, job: u32, worker: NodeId, name: &str) -> Result<()> {
        self.entrust_as(job, worker, name, false)
    }

    /// The same for a job that has to wait for others, which this machine does too.
    pub fn entrust_before_its_time(&self, job: u32, worker: NodeId, name: &str) -> Result<()> {
        self.entrust_as(job, worker, name, true)
    }

    fn entrust_as(&self, job: u32, worker: NodeId, name: &str, makes_inputs: bool) -> Result<()> {
        let known_at = Some(Instant::now());
        let before = self.of(job).filter(|keeper| keeper.worker == worker && keeper.name == name);
        let is_new = before.is_none();
        let keeper = before.unwrap_or_else(|| Keeper {
            worker,
            name: name.to_owned(),
            since: Utc::now(),
            makes_inputs,
            is_ready: false,
            known_at,
            is_given_up: false,
        });
        if is_new {
            self.diary.remember_keeper(job, Some(&keeper))?;
        }
        self.list.send_if_modified(|list| {
            list.insert(job, Keeper { known_at, is_given_up: false, ..keeper });
            is_new
        });
        Ok(())
    }

    /// The keeper of a job has all the files that it needs.
    pub fn is_ready(&self, job: u32) {
        // Only now it can hear which of our jobs come before this one.
        self.list.send_if_modified(|list| {
            list.get_mut(&job).is_some_and(|keeper| !mem::replace(&mut keeper.is_ready, true))
        });
    }

    /// The keeper of a job does nothing more by itself, until it hears from us again.
    pub fn has_stopped(&self, job: u32) {
        self.change(job, |keeper| keeper.is_ready = false);
    }

    /// We know all that the keeper of a job had done at this moment.
    pub fn is_known(&self, job: u32, time: Instant) {
        self.change(job, |keeper| {
            (keeper.known_at, keeper.is_given_up) = (Some(time), false);
        });
    }

    /// This machine is out of reach. If it is the keeper of the job, it may go on without
    /// telling us.
    pub fn lose_sight(&self, job: u32, worker: NodeId) {
        self.change(job, |keeper| {
            if keeper.worker == worker {
                keeper.known_at = None;
            }
        });
    }

    /// Others may go on with a job, although its keeper is away.
    pub fn give_up(&self, job: u32) {
        self.change(job, |keeper| keeper.is_given_up = true);
    }

    fn change(&self, job: u32, change: impl FnOnce(&mut Keeper)) {
        // No other machine has to know about this.
        self.list.send_if_modified(|list| {
            list.get_mut(&job).map(change);
            false
        });
    }

    /// Nobody keeps this job any more: it has ended, or goes on elsewhere.
    pub fn dismiss(&self, job: u32) -> Result<()> {
        if self.of(job).is_some() {
            self.diary.remember_keeper(job, None)?;
            self.list.send_modify(|list| {
                list.remove(&job);
            });
        }
        Ok(())
    }

    /// Whoever our owner no longer trusts keeps nothing of ours.
    pub fn keep_only(&self, trusted: &[TrustedNode]) -> Result<()> {
        let is_trusted = |keeper: &Keeper| trusted.iter().any(|other| other.id == keeper.worker);
        let list = self.list.borrow().clone();
        let mut others = list.iter().filter(|(_, keeper)| !is_trusted(keeper));
        others.try_for_each(|(job, _)| self.dismiss(*job))
    }

    /// What a machine calls those of these jobs that it has to keep, in the same order.
    pub fn kept_by(&self, worker: NodeId, jobs: impl IntoIterator<Item = u32>) -> Vec<String> {
        let list = self.list.borrow();
        let keepers = jobs.into_iter().filter_map(|job| list.get(&job));
        let theirs = keepers.filter(|keeper| keeper.worker == worker);
        theirs.map(|keeper| keeper.name.clone()).collect()
    }

    /// Our owner has put a job before the others, which its keeper has to know.
    pub fn report_new_order(&self) {
        self.list.send_modify(|_| {});
    }

    /// Reports when a machine has one more training to keep, or one less, or has to do them
    /// in another order.
    pub fn changes(&self) -> watch::Receiver<BTreeMap<u32, Keeper>> {
        self.list.subscribe()
    }
}

impl Keeper {
    /// How long it may have worked for us at most.
    pub fn longest_work(&self) -> Duration {
        // If someone has set the clock back, we cannot tell.
        (Utc::now() - self.since).to_std().unwrap_or(Duration::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::tests::{TRAINING, add_to, no_jobs};
    use crate::round::tests::someone;

    #[test]
    fn a_job_has_the_keeper_that_got_its_last_round() {
        let jobs = no_jobs();
        let (one, other) = (add_to(&jobs, TRAINING).number, add_to(&jobs, TRAINING).number);
        let keepers = &jobs.keepers;
        assert_eq!(keepers.of(one), None);

        let mut changes = keepers.changes();
        keepers.entrust(one, someone(1), "unet-1").unwrap();
        keepers.entrust(other, someone(1), "yolo-1").unwrap();
        assert!(changes.has_changed().unwrap());
        let kept_by = |machine, jobs: [u32; 2]| keepers.kept_by(someone(machine), jobs);
        assert_eq!(kept_by(1, [one, other]), ["unet-1", "yolo-1"]);
        assert_eq!(kept_by(1, [other, one]), ["yolo-1", "unet-1"]);
        let since = keepers.of(one).unwrap().since;

        // One more round changes nothing that others have to know.
        keepers.is_ready(one);
        changes.mark_unchanged();
        keepers.is_ready(one);
        keepers.entrust(one, someone(1), "unet-1").unwrap();
        assert!(!changes.has_changed().unwrap());
        let keeper = keepers.of(one).unwrap();
        assert!(keeper.is_ready && keeper.since == since);

        keepers.entrust(one, someone(2), "unet-1").unwrap();
        assert!(!keepers.of(one).unwrap().is_ready);
        keepers.dismiss(other).unwrap();
        assert!(kept_by(1, [one, other]).is_empty());
        assert_eq!(kept_by(2, [one, other]), ["unet-1"]);
    }

    #[test]
    fn a_node_that_starts_again_knows_who_keeps_its_jobs() {
        let jobs = no_jobs();
        let [kept, dismissed] = [0; 2].map(|_| add_to(&jobs, TRAINING).number);
        for job in [kept, dismissed] {
            jobs.keepers.entrust(job, someone(1), "unet-1").unwrap();
        }
        jobs.keepers.dismiss(dismissed).unwrap();

        let keepers = Keepers::read(jobs.diary.clone(), [kept, dismissed]).unwrap();
        let keeper = keepers.of(kept).unwrap();
        assert_eq!((keeper.worker, keeper.name.as_str()), (someone(1), "unet-1"));
        assert_eq!(keeper.known_at, None, "it may have gone on in the meantime");
        assert_eq!(keepers.of(dismissed), None);
    }
}
