//! Tries a job on our own machine while it waits for its turn.
//!
//! A job may wait for hours, and then stop at once because of a mistake in its script. So
//! this runs its first unit here for a minute at most, in the same closed container and
//! with the same limits as anywhere else. What it leaves is thrown away.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};
use tracing::debug;

use crate::job::WorkUnit;
use crate::jobs::Job;
use crate::node::Node;
use crate::quantity::TimeSpan;
use crate::runner::Outcome;
use crate::running::{End, Run};
use crate::store::FileHash;
use crate::units::Units;
use crate::worker;

/// Most jobs start sooner, and then there is nothing to try.
const TIME_TO_SETTLE: Duration = Duration::from_secs(5);
/// Our machine has other things to do too. Most mistakes show up before the first step.
const LONGEST_REHEARSAL: Duration = Duration::from_secs(60);
/// If this machine has no room for it now, it may have some later.
const TIME_TO_LOOK_AGAIN: Duration = Duration::from_secs(10);

/// Finds out whether a job of ours has a mistake.
pub struct Rehearsal {
    node: Arc<Node>,
    job: Arc<Job>,
    /// When to look whether it can begin. Missing if the job does not wait, or if there is
    /// nothing more to find out.
    next_look: Option<Instant>,
    /// Whether the job was waiting when we last looked.
    was_waiting: bool,
    /// Returns the mistake, if there is one.
    running: JoinSet<Result<Option<String>>>,
}

impl Rehearsal {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Rehearsal {
        Rehearsal { node, job, next_look: None, was_waiting: false, running: JoinSet::new() }
    }

    /// The job is waiting for its first turn with these units, or not. As soon as that has
    /// come, the rehearsal makes room.
    pub fn follow(&mut self, is_waiting: bool, units: &Units) -> Result<()> {
        if is_waiting != self.was_waiting {
            self.was_waiting = is_waiting;
            self.next_look = is_waiting.then(|| Instant::now() + TIME_TO_SETTLE);
            self.running = JoinSet::new();
        }
        if self.next_look.is_none_or(|time| Instant::now() < time) {
            return Ok(());
        }
        let unit = units.unit(0);
        if !self.can_begin(&unit) {
            self.next_look = Some(Instant::now() + TIME_TO_LOOK_AGAIN);
            return Ok(());
        }
        self.next_look = None;
        // If the same program has run or was tried before, its owner knows how it went.
        if self.node.jobs.remember_program(program_of(&self.job, units)?) {
            self.running.spawn(rehearse(self.node.clone(), unit));
        }
        Ok(())
    }

    /// Whether this machine has time and room for it at the moment.
    fn can_begin(&self, unit: &WorkUnit) -> bool {
        let (queue, needs) = (&self.node.queue, &unit.needs);
        let machine = worker::machine_for(&self.node, self.node.id, needs);
        let has_room = |device| queue.has_room_now(&needs.limits, device);
        !queue.is_unplugged() && machine.is_ok_and(|machine| has_room(machine.device))
    }

    /// Waits until it is time to look again. Fails if the job has a mistake.
    pub async fn wait_for_news(&mut self) -> Result<()> {
        let Some(end) = self.running.join_next().await else {
            match self.next_look {
                Some(time) => sleep_until(time).await,
                None => pending().await,
            }
            return Ok(());
        };
        match end? {
            Ok(None) => {
                let news = "while this job waits, it was tried on this machine, and went well";
                self.job.progress.tell(news.into());
            }
            Ok(Some(mistake)) => bail!(
                "while this job was waiting for its turn, it was tried on this machine, and \
                 {mistake}\n\nIf this only happens here, go on with it: it will not be tried \
                 again. If it cannot do without a GPU, write gpu = \"required\" under [limits]"
            ),
            // Then it finds out when its turn comes, as it would without this.
            Err(error) => debug!("cannot try job {}: {error:#}", self.job.number),
        }
        Ok(())
    }
}

/// What makes two jobs go wrong in the same way: their command, scripts and data.
pub fn program_of(job: &Job, units: &Units) -> Result<FileHash> {
    let (what, unit) = (&job.manifest.job, units.unit(0));
    let program = (&what.image, &what.run, &unit.needs.libraries, &unit.files);
    Ok(FileHash::of(&serde_json::to_vec(&program)?))
}

/// Runs a unit for a short time. Returns what went wrong, if it is the fault of the job.
async fn rehearse(node: Arc<Node>, unit: WorkUnit) -> Result<Option<String>> {
    let files = node.store.reserve(&unit.files)?;
    let turn = worker::give_turn(&node, node.id, &unit.needs).await?;
    // Here it is not the job that sets the time.
    let mut unit = unit;
    unit.needs.limits.timeout = TimeSpan(2 * LONGEST_REHEARSAL.as_secs());
    let run = Run::start(&node, node.id, &unit, turn, files);
    let Ok(end) = timeout(LONGEST_REHEARSAL, run.wait_for_the_end()).await else {
        return Ok(None);
    };
    match end {
        // Another machine may have more memory.
        End::Over(Outcome::Failed { was_killed: true, .. }) => bail!("it needs more memory"),
        End::Over(Outcome::Failed { reason, .. }) => Ok(Some(reason)),
        End::Over(Outcome::Finished { .. }) => Ok(None),
        End::TakenBack => bail!("this machine is closing"),
        End::Broken(reason) => bail!(reason),
    }
}
