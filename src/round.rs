//! Keeps track of one round: which units are done, running or still to do.
//!
//! This is only bookkeeping. `scheduler.rs` talks to the workers.

use crate::job::WorkUnit;
use crate::requester::Delivery;

/// A unit that fails this many times stops the job.
const MOST_FAILURES: u32 = 2;

pub struct Round {
    units: Vec<Progress>,
}

struct Progress {
    unit: WorkUnit,
    state: State,
    failures: u32,
}

enum State {
    ToDo,
    /// Running on a machine of this speed.
    Running(f64),
    Done(Delivery),
}

impl Round {
    pub fn new(units: Vec<WorkUnit>) -> Round {
        let start = |unit| Progress { unit, state: State::ToDo, failures: 0 };
        Round { units: units.into_iter().map(start).collect() }
    }

    pub fn is_over(&self) -> bool {
        self.units.iter().all(|progress| matches!(progress.state, State::Done(_)))
    }

    /// Whether a machine of this speed should get one of the units left.
    ///
    /// A slow machine that takes one of the last units keeps everybody
    /// waiting. It gets one only if the fastest machine at work could not do
    /// all that is left in the same time.
    pub fn has_work_for(&self, speed: f64) -> bool {
        let mut left = 0.0;
        let mut fastest: f64 = 0.0;
        for progress in &self.units {
            match progress.state {
                State::ToDo => left += 1.0,
                State::Running(speed) => fastest = fastest.max(speed),
                State::Done(_) => {}
            }
        }
        left > 0.0 && speed * left >= fastest
    }

    /// Picks the next unit for a machine of this speed.
    pub fn hand_out(&mut self, speed: f64) -> Option<WorkUnit> {
        if !self.has_work_for(speed) {
            return None;
        }
        let next = self.units.iter_mut().find(|progress| matches!(progress.state, State::ToDo))?;
        next.state = State::Running(speed);
        Some(next.unit.clone())
    }

    pub fn finished(&mut self, unit: u32, delivery: Delivery) {
        self.units[unit as usize].state = State::Done(delivery);
    }

    /// The worker is gone: someone else will run the unit.
    pub fn put_back(&mut self, unit: u32) {
        self.units[unit as usize].state = State::ToDo;
    }

    /// The unit went wrong. Returns whether it deserves another attempt.
    pub fn failed(&mut self, unit: u32) -> bool {
        self.put_back(unit);
        let progress = &mut self.units[unit as usize];
        progress.failures += 1;
        progress.failures < MOST_FAILURES
    }

    /// What the units gave back, in order.
    pub fn into_deliveries(self) -> Vec<Delivery> {
        let done = |progress: Progress| match progress.state {
            State::Done(delivery) => Some(delivery),
            _ => None,
        };
        self.units.into_iter().filter_map(done).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Limits;

    fn round_of(units: u32) -> Round {
        let unit = |unit| WorkUnit {
            job: "job".into(),
            unit,
            units,
            round: 0,
            seed: 0,
            image: "torch".into(),
            run: vec!["python".into()],
            limits: Limits::default(),
            files: vec![],
        };
        Round::new((0..units).map(unit).collect())
    }

    #[test]
    fn a_unit_whose_worker_disappears_is_handed_out_again() {
        let mut round = round_of(2);
        assert_eq!(round.hand_out(1.0).unwrap().unit, 0);
        assert_eq!(round.hand_out(1.0).unwrap().unit, 1);
        assert!(round.hand_out(1.0).is_none());
        round.put_back(0);
        assert_eq!(round.hand_out(1.0).unwrap().unit, 0);
    }

    #[test]
    fn a_slow_machine_does_not_get_the_last_units() {
        let mut round = round_of(30);
        let (fast, slow) = (100.0, 10.0);
        round.hand_out(fast).unwrap();
        assert!(round.has_work_for(slow), "29 units are left: the slow machine helps");
        for _ in 0..20 {
            round.hand_out(fast).unwrap();
        }
        assert!(!round.has_work_for(slow), "9 units are left: the fast machine is quicker alone");
    }

    #[test]
    fn a_slow_machine_works_when_there_is_no_faster_one() {
        assert!(round_of(1).hand_out(0.1).is_some());
    }

    #[test]
    fn a_unit_that_keeps_failing_is_given_up() {
        let mut round = round_of(1);
        assert!(round.failed(0));
        assert!(!round.failed(0));
    }
}
