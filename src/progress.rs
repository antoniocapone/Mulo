//! How a job is going: what it says, and what has become of its units.
//!
//! The job writes here and never waits for anyone. Whoever wants to know, such
//! as the terminal that sent the job, reads at its own pace.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::net::NodeId;

/// Older lines are forgotten. This is enough for a reader to catch up.
const MOST_LINES: usize = 1000;

/// Where a job writes. All copies are the same report.
#[derive(Clone, Default)]
pub struct Progress(watch::Sender<Report>);

/// What there is to know about a job at one moment.
#[derive(Default)]
pub struct Report {
    /// The units of every round that has started.
    pub rounds: Vec<Vec<UnitState>>,
    /// The last things that the job said.
    pub lines: VecDeque<String>,
    /// How many lines came before these.
    forgotten: usize,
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
    pub fn tell(&self, line: String) {
        self.0.send_modify(|report| {
            if report.lines.len() == MOST_LINES {
                report.lines.pop_front();
                report.forgotten += 1;
            }
            report.lines.push_back(line);
        });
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

    /// To be called once, when nothing of the job is running any more.
    pub fn end(&self, end: End) {
        self.0.send_modify(|report| {
            for unit in report.rounds.iter_mut().flatten() {
                if matches!(unit, UnitState::RunningOn(_)) {
                    *unit = UnitState::ToDo;
                }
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

#[cfg(test)]
mod tests {
    use tokio::task::JoinHandle;

    use super::*;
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
