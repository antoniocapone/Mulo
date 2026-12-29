//! How a job is going: what it says, and what has become of its units.
//!
//! The job writes here and never waits for anyone. Whoever wants to know, such
//! as the terminal that sent the job, reads at its own pace.

use std::collections::VecDeque;
use std::fmt;
use std::mem;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::best::BestRound;
use crate::log::Log;
use crate::net::NodeId;

/// Older lines are only in the log. This is enough for a reader to catch up.
const MOST_LINES: usize = 1000;

/// Where a job writes. All copies are the same report.
#[derive(Clone, Default)]
pub struct Progress(watch::Sender<Report>);

/// What there is to know about a job at one moment.
#[derive(Default)]
pub struct Report {
    /// The units of every round that has started.
    pub rounds: Vec<Vec<UnitState>>,
    /// Missing if the job does not look for it, or has not found it yet.
    pub best: Option<BestRound>,
    /// The number of the job that has to end before this one can go on, because it
    /// makes what this one needs, or uses the machine where this one goes.
    pub waiting_for: Option<u32>,
    /// Missing if nobody can tell, for example because nobody is working on it.
    pub expected_end: Option<Instant>,
    /// The last things that the job said.
    pub lines: VecDeque<String>,
    /// How many lines came before these.
    forgotten: usize,
    /// Where all lines go, as long as the job runs and this is possible.
    log: Option<Log>,
    /// Missing until the job ends.
    pub end: Option<End>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UnitState {
    ToDo,
    RunningOn(NodeId),
    DoneBy(NodeId),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum End {
    Done,
    Failed(String),
    Cancelled,
    /// The node is closing. The job goes on when it starts again.
    Interrupted,
}

impl Progress {
    /// Writes down in this log what the job has already said, and all that it
    /// says from now on until it ends.
    pub fn write_down_in(&self, log: Log) {
        self.0.send_modify(|report| {
            report.log = Some(log);
            mem::take(&mut report.lines).into_iter().for_each(|line| report.add(line));
        });
    }

    pub fn tell(&self, line: String) {
        self.0.send_modify(|report| report.add(line));
    }

    /// Shows what has become of the units of a round.
    pub fn show_units(&self, round: u32, units: Vec<UnitState>) {
        self.0.send_if_modified(|report| {
            let round = round as usize;
            if report.rounds.get(round) == Some(&units) {
                return false;
            }
            report.rounds.resize(report.rounds.len().max(round + 1), Vec::new());
            report.rounds[round] = units;
            true
        });
    }

    pub fn show_best(&self, best: BestRound) {
        self.0.send_modify(|report| report.best = Some(best));
    }

    pub fn show_waiting_for(&self, job: Option<u32>) {
        self.0.send_modify(|report| report.waiting_for = job);
    }

    pub fn show_expected_end(&self, time: Option<Instant>) {
        self.0.send_modify(|report| report.expected_end = time);
    }

    /// To be called once, when nothing of the job is running any more.
    pub fn end(&self, end: End) {
        self.0.send_modify(|report| {
            for unit in report.rounds.iter_mut().flatten() {
                if matches!(unit, UnitState::RunningOn(_)) {
                    *unit = UnitState::ToDo;
                }
            }
            if let Some(log) = report.log.take() {
                // The job is over, so there is nothing to do if this fails.
                let _ = log.close(&end.to_string());
            }
            report.end = Some(end);
        });
    }

    /// How the job is going right now. It cannot write while someone holds on
    /// to this.
    pub fn report(&self) -> watch::Ref<'_, Report> {
        self.0.borrow()
    }

    /// Waits until the job ends, and returns how it ended.
    pub async fn wait_for_the_end(&self) -> End {
        let mut reports = self.0.subscribe();
        // This cannot fail, because `self` can still write.
        let ended = reports.wait_for(|report| report.end.is_some()).await.unwrap();
        ended.end.clone().unwrap()
    }

    /// Passes on everything that the job says, until it ends. Returns how it
    /// ended.
    pub async fn follow(&self, listener: &mpsc::Sender<String>) -> End {
        let mut reports = self.0.subscribe();
        let mut heard: usize = 0;
        loop {
            let (lines, end) = {
                let report = reports.borrow_and_update();
                let already_heard = heard.saturating_sub(report.forgotten);
                let new_lines = report.lines.iter().skip(already_heard).cloned();
                heard = report.forgotten + report.lines.len();
                (new_lines.collect::<Vec<_>>(), report.end.clone())
            };
            for line in lines {
                // If nobody listens any more, there is nothing to do about it.
                let _ = listener.send(line).await;
            }
            if let Some(end) = end {
                return end;
            }
            reports.changed().await.unwrap();
        }
    }
}

impl Report {
    /// How many rounds are over. They come one after the other.
    pub fn rounds_over(&self) -> u32 {
        let is_done = |unit: &UnitState| matches!(unit, UnitState::DoneBy(_));
        let is_over = |units: &&Vec<_>| !units.is_empty() && units.iter().all(is_done);
        self.rounds.iter().take_while(is_over).count() as u32
    }

    fn add(&mut self, line: String) {
        if let Some(log) = &mut self.log
            && let Err(error) = log.add(&line)
        {
            self.log = None;
            self.add(format!("cannot write down what this job says any more: {error}"));
        }
        if self.lines.len() == MOST_LINES {
            self.lines.pop_front();
            self.forgotten += 1;
        }
        self.lines.push_back(line);
    }
}

impl fmt::Display for End {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            End::Done => write!(text, "done"),
            End::Failed(reason) => write!(text, "failed: {reason}"),
            End::Cancelled => write!(text, "cancelled"),
            End::Interrupted => write!(text, "interrupted until the node starts again"),
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::task::JoinHandle;

    use super::*;
    use crate::log::tests::log_on_a_full_disk;
    use crate::round::tests::someone;

    /// Follows a job in the background, as a terminal does.
    fn follow(progress: &Progress) -> (JoinHandle<End>, mpsc::Receiver<String>) {
        let progress = progress.clone();
        let (listener, lines) = mpsc::channel(1);
        (tokio::spawn(async move { progress.follow(&listener).await }), lines)
    }

    #[tokio::test]
    async fn whoever_follows_a_job_hears_everything_once() {
        let progress = Progress::default();
        progress.tell("said before anyone listened".into());
        let (follower, mut lines) = follow(&progress);
        assert_eq!(lines.recv().await.unwrap(), "said before anyone listened");
        progress.tell("one".into());
        assert_eq!(lines.recv().await.unwrap(), "one");
        progress.tell("two".into());
        progress.end(End::Done);
        assert_eq!(lines.recv().await.unwrap(), "two");
        assert_eq!(lines.recv().await, None);
        assert_eq!(follower.await.unwrap(), End::Done);
    }

    #[tokio::test]
    async fn whoever_does_not_keep_up_misses_the_oldest_lines() {
        let progress = Progress::default();
        progress.tell("first".into());
        let (_follower, mut lines) = follow(&progress);
        assert_eq!(lines.recv().await.unwrap(), "first");
        (0..3 * MOST_LINES).for_each(|number| progress.tell(number.to_string()));
        progress.end(End::Cancelled);
        for number in 2 * MOST_LINES..3 * MOST_LINES {
            assert_eq!(lines.recv().await.unwrap(), number.to_string());
        }
        assert_eq!(lines.recv().await, None);
    }

    #[test]
    fn a_job_that_fills_the_disk_says_so_once_and_goes_on_without_a_log() {
        let progress = Progress::default();
        progress.write_down_in(log_on_a_full_disk());
        for line in ["one", "two"] {
            progress.tell(line.into());
        }
        progress.end(End::Done);
        let lines = &progress.report().lines;
        assert!(lines[0].contains("No space left on device"), "{lines:?}");
        assert_eq!(lines.range(1..).collect::<Vec<_>>(), ["one", "two"]);
    }

    #[test]
    fn the_units_of_every_round_are_remembered() {
        let progress = Progress::default();
        let (done, running) = (UnitState::DoneBy(someone(1)), UnitState::RunningOn(someone(2)));
        progress.show_units(0, vec![running]);
        progress.show_units(0, vec![done]);
        progress.show_units(1, vec![running]);
        assert_eq!(progress.report().rounds, [[done], [running]]);
        progress.end(End::Cancelled);
        assert_eq!(progress.report().rounds, [[done], [UnitState::ToDo]]);
    }
}
