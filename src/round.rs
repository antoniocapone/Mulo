//! Keeps track of one round: which units are done, running or still to do.
//!
//! This is only bookkeeping. `scheduler.rs` talks to the workers.

use std::collections::{BTreeMap, BTreeSet};

use tokio::time::Instant;

use crate::audit::Opinion;
use crate::net::NodeId;
use crate::progress::UnitState;
use crate::reduce::Outline;
use crate::requester::Delivery;

pub struct Round {
    /// In the order of their numbers.
    units: Vec<Progress>,
}

/// How a unit is doing.
struct Progress {
    /// The machines that are running it. The second one, if any, repeats it to
    /// compare the results.
    runs: Vec<Run>,
    /// Missing until one of them has finished.
    done: Option<Done>,
    /// Where it went wrong. A machine is here once for every time.
    failed_on: Vec<NodeId>,
}

pub struct Run {
    pub worker: NodeId,
    pub speed: f64,
    pub since: Instant,
}

struct Done {
    opinion: Opinion,
    /// Whether we know that the result is right.
    confirmed: bool,
    /// Whether it is already in the results folder.
    saved: bool,
}

impl Round {
    /// Starts a round with this many units. Some of them may already be `done_by`
    /// someone, if the job goes on after a stop. What they gave back is saved.
    pub fn new(units: u32, done_by: &BTreeMap<u32, NodeId>) -> Round {
        let start = |unit| {
            let done = done_by.get(&unit).map(|worker| Done {
                opinion: Opinion { worker: *worker, delivery: Delivery::default() },
                confirmed: false,
                saved: true,
            });
            Progress { runs: Vec::new(), done, failed_on: Vec::new() }
        };
        Round { units: (0..units).map(start).collect() }
    }

    pub fn is_over(&self) -> bool {
        self.units.iter().all(|progress| progress.done.is_some())
    }

    /// Whether a machine of this speed should get one of the units left.
    ///
    /// A slow machine that takes one of the last units keeps everybody
    /// waiting. It gets one only if the others, in the time it needs, could
    /// not finish what they are doing and then do all that is left. This
    /// counts as if they had just begun, as they have when a round starts.
    pub fn has_work_for(&self, speed: f64) -> bool {
        let mut left = 0.0;
        let mut running = 0.0;
        let mut done_meanwhile = 0.0;
        for progress in self.units.iter().filter(|progress| progress.done.is_none()) {
            if let Some(run) = progress.runs.first() {
                running += 1.0;
                done_meanwhile += (run.speed / speed).floor();
            } else {
                left += 1.0;
            }
        }
        left > 0.0 && done_meanwhile < running + left
    }

    /// Which of these machines, each with its speed, would be the first to finish one
    /// more unit. Returns its position.
    ///
    /// Units that run side by side slow each other down. So a machine shares its speed
    /// among them, and the next unit goes there only if no other one is faster alone.
    pub fn fastest_of(&self, machines: impl Iterator<Item = (NodeId, f64)>) -> Option<usize> {
        let speed_for_one_more = |(worker, speed): (NodeId, f64)| {
            let units = self.runs().filter(|run| run.worker == worker).count();
            speed / (units + 1) as f64
        };
        let speeds = machines.map(speed_for_one_more).enumerate();
        // The first counts if several are as fast.
        speeds.min_by(|(_, a), (_, b)| b.total_cmp(a)).map(|(position, _)| position)
    }

    /// Picks the next unit for a machine of this speed. Better one of those that
    /// it `knows` from an earlier round, because it already has their files.
    pub fn hand_out(&mut self, worker: NodeId, speed: f64, knows: &BTreeSet<u32>) -> Option<u32> {
        if !self.has_work_for(speed) {
            return None;
        }
        let to_do = (0..).zip(&mut self.units).filter(|(_, progress)| progress.is_to_do());
        let (unit, progress) = to_do.min_by_key(|(unit, _)| !knows.contains(unit))?;
        progress.runs.push(Run { worker, speed, since: Instant::now() });
        Some(unit)
    }

    /// Takes note that one more machine is running a unit, to compare the
    /// results.
    pub fn is_repeated_by(&mut self, unit: u32, worker: NodeId, speed: f64) {
        self.units[unit as usize].runs.push(Run { worker, speed, since: Instant::now() });
    }

    /// All that is running now, also what is only repeated.
    pub fn runs(&self) -> impl Iterator<Item = &Run> {
        self.units.iter().flat_map(|progress| &progress.runs)
    }

    /// Who is doing a unit, unless it is done or still to do.
    pub fn run_of(&self, unit: u32) -> Option<&Run> {
        let progress = &self.units[unit as usize];
        progress.runs.first().filter(|_| progress.done.is_none())
    }

    /// How many units nobody has begun, or has to begin again.
    pub fn units_to_do(&self) -> usize {
        self.units.iter().filter(|progress| progress.is_to_do()).count()
    }

    /// Takes note of a result. If two machines ran the unit, the first counts.
    pub fn finished(&mut self, unit: u32, opinion: Opinion) {
        self.stopped(unit, opinion.worker);
        let done = &mut self.units[unit as usize].done;
        done.get_or_insert(Done { opinion, confirmed: false, saved: false });
    }

    /// This is the right result, whatever we had before.
    pub fn confirm(&mut self, unit: u32, opinion: Opinion) {
        self.units[unit as usize].done = Some(Done { opinion, confirmed: true, saved: false });
    }

    /// Takes note that a worker is no longer running a unit. If nobody else is,
    /// and nobody has finished it, the unit is still to do.
    pub fn stopped(&mut self, unit: u32, worker: NodeId) {
        self.units[unit as usize].runs.retain(|run| run.worker != worker);
    }

    /// Takes note that a unit went wrong on a machine. Returns false if this does
    /// not count, because it was only a second opinion.
    pub fn failed(&mut self, unit: u32, worker: NodeId) -> bool {
        let progress = &mut self.units[unit as usize];
        let counts = progress.done.is_none() && progress.first_worker() == Some(worker);
        if counts {
            progress.failed_on.push(worker);
        }
        counts
    }

    /// The machines where a unit went wrong so far, once for every time.
    pub fn failed_on(&self, unit: u32) -> &[NodeId] {
        &self.units[unit as usize].failed_on
    }

    /// What the state of each unit is like, and who has made it. Returns nothing as
    /// long as some units are not done, or if there are no states to average.
    pub fn states_to_average(&self) -> Vec<(NodeId, Outline)> {
        let state = |progress: &Progress| {
            let opinion = &progress.done.as_ref()?.opinion;
            Some((opinion.worker, opinion.delivery.outline.clone()?))
        };
        self.units.iter().map(state).collect::<Option<_>>().unwrap_or_default()
    }

    /// The result of a unit is of no use after all, as if the unit had failed.
    pub fn take_back(&mut self, unit: u32) {
        let progress = &mut self.units[unit as usize];
        let done = progress.done.take();
        progress.failed_on.extend(done.map(|done| done.opinion.worker));
    }

    /// Takes all units away from a liar, except those that we know are right.
    /// Returns those to do again.
    pub fn take_back_from(&mut self, liar: NodeId) -> Vec<u32> {
        let mut taken_back = Vec::new();
        for (unit, progress) in (0..).zip(&mut self.units) {
            let is_theirs = match &progress.done {
                Some(done) => !done.confirmed && done.opinion.worker == liar,
                None => progress.first_worker() == Some(liar),
            };
            if is_theirs {
                progress.done = None;
                taken_back.push(unit);
            }
            progress.runs.retain(|run| run.worker != liar);
        }
        taken_back
    }

    /// The results to save now: those of the units that are settled, unless
    /// they have been saved before.
    pub fn take_unsaved(&mut self, is_settled: impl Fn(u32) -> bool) -> Vec<(u32, Opinion)> {
        let mut results = Vec::new();
        for (unit, progress) in (0..).zip(&mut self.units) {
            if let Some(done) = &mut progress.done
                && !done.saved
                && is_settled(unit)
            {
                done.saved = true;
                results.push((unit, done.opinion.clone()));
            }
        }
        results
    }

    /// What has become of each unit, in order.
    pub fn states(&self) -> Vec<UnitState> {
        let state = |progress: &Progress| match (&progress.done, progress.first_worker()) {
            (Some(done), _) => UnitState::DoneBy(done.opinion.worker),
            (None, Some(worker)) => UnitState::RunningOn(worker),
            (None, None) => UnitState::ToDo,
        };
        self.units.iter().map(state).collect()
    }

    /// What the units gave back, and who did them, in order.
    pub fn into_opinions(self) -> Vec<Opinion> {
        let done = self.units.into_iter().filter_map(|progress| progress.done);
        done.map(|done| done.opinion).collect()
    }
}

impl Progress {
    fn is_to_do(&self) -> bool {
        self.done.is_none() && self.runs.is_empty()
    }

    fn first_worker(&self) -> Option<NodeId> {
        self.runs.first().map(|run| run.worker)
    }
}

#[cfg(test)]
pub mod tests {
    use iroh::SecretKey;

    use super::*;

    const NOTHING: BTreeSet<u32> = BTreeSet::new();

    pub fn someone(number: u8) -> NodeId {
        key_of(number).public()
    }

    pub fn key_of(number: u8) -> SecretKey {
        SecretKey::from_bytes(&[number; 32])
    }

    fn round_of(units: u32) -> Round {
        Round::new(units, &BTreeMap::new())
    }

    fn result_of(worker: NodeId) -> Opinion {
        Opinion { worker, delivery: Delivery::default() }
    }

    #[test]
    fn a_unit_whose_worker_disappears_is_handed_out_again() {
        let mut round = round_of(2);
        assert_eq!(round.hand_out(someone(1), 1.0, &NOTHING), Some(0));
        assert_eq!(round.hand_out(someone(2), 1.0, &NOTHING), Some(1));
        assert_eq!(round.hand_out(someone(3), 1.0, &NOTHING), None);
        round.stopped(0, someone(1));
        assert_eq!(round.hand_out(someone(3), 1.0, &NOTHING), Some(0));
    }

    #[test]
    fn a_machine_prefers_the_units_that_it_knows() {
        let mut round = round_of(4);
        let knows = BTreeSet::from([2, 3]);
        let order = (0..4).map(|_| round.hand_out(someone(1), 1.0, &knows).unwrap());
        assert_eq!(order.collect::<Vec<_>>(), [2, 3, 0, 1]);
    }

    #[test]
    fn a_unit_that_someone_is_repeating_goes_on_there_if_its_worker_disappears() {
        let mut round = round_of(1);
        round.hand_out(someone(1), 1.0, &NOTHING).unwrap();
        round.is_repeated_by(0, someone(2), 1.0);
        round.stopped(0, someone(1));
        assert!(round.hand_out(someone(3), 1.0, &NOTHING).is_none());
        assert_eq!(round.states(), [UnitState::RunningOn(someone(2))]);

        round.stopped(0, someone(2));
        assert!(round.hand_out(someone(3), 1.0, &NOTHING).is_some(), "nobody is running it");
    }

    #[test]
    fn a_slow_machine_does_not_get_the_last_units() {
        let mut round = round_of(30);
        let (fast, slow) = (100.0, 10.0);
        round.hand_out(someone(1), fast, &NOTHING).unwrap();
        assert!(round.has_work_for(slow), "29 units are left: the slow machine helps");
        for _ in 0..20 {
            round.hand_out(someone(1), fast, &NOTHING).unwrap();
        }
        assert!(!round.has_work_for(slow), "9 units are left: the fast machine is quicker alone");
    }

    #[test]
    fn machines_that_are_almost_as_fast_share_a_round() {
        let mut round = round_of(3);
        round.hand_out(someone(1), 100.0, &NOTHING).unwrap();
        round.hand_out(someone(2), 90.0, &NOTHING).unwrap();
        assert!(round.has_work_for(80.0), "the others are busy for almost as long");
        assert!(!round.has_work_for(40.0), "the others are done with everything before it");
    }

    /// Deals the units of a round to machines with these speeds, each with room for all
    /// of them. Returns how many each one gets.
    fn deal(units: u32, speeds: &[f64]) -> Vec<usize> {
        let mut round = round_of(units);
        let machines = || (1..).map(someone).zip(speeds.iter().copied());
        for _ in 0..units {
            let (worker, speed) = machines().nth(round.fastest_of(machines()).unwrap()).unwrap();
            round.hand_out(worker, speed, &NOTHING).unwrap();
        }
        let units_of = |who| round.runs().filter(|run| run.worker == who).count();
        machines().map(|(who, _)| units_of(who)).collect()
    }

    #[test]
    fn a_machine_gets_one_more_unit_only_if_no_other_would_do_it_sooner() {
        assert_eq!(deal(2, &[1.0, 1.0]), [1, 1]);
        assert_eq!(deal(2, &[1.9, 1.0]), [1, 1], "side by side they would take longer");
        assert_eq!(deal(2, &[2.1, 1.0]), [2, 0], "the slow one would keep everybody waiting");
        assert_eq!(deal(5, &[1.0, 1.5, 0.9]), [2, 2, 1]);
        assert_eq!(deal(3, &[1.0]), [3], "there is no other");
    }

    #[test]
    fn a_slow_machine_works_when_there_is_no_faster_one() {
        assert!(round_of(1).hand_out(someone(1), 0.1, &NOTHING).is_some());
    }

    #[test]
    fn a_second_opinion_that_fails_does_not_count() {
        let mut round = round_of(1);
        round.hand_out(someone(1), 1.0, &NOTHING).unwrap();
        round.is_repeated_by(0, someone(2), 1.0);
        assert!(round.failed(0, someone(1)));
        assert!(!round.failed(0, someone(2)));
        assert!(round.failed(0, someone(1)));
        assert_eq!(round.failed_on(0), [someone(1), someone(1)]);
    }

    #[test]
    fn what_a_liar_did_is_done_again_unless_someone_confirmed_it() {
        let (liar, honest) = (someone(1), someone(2));
        let mut round = round_of(4);
        round.finished(0, result_of(liar));
        round.finished(1, result_of(liar));
        round.finished(2, result_of(honest));
        round.confirm(1, result_of(liar));
        round.hand_out(liar, 1.0, &NOTHING).unwrap();
        assert_eq!(round.take_back_from(liar), [0, 3]);
        assert_eq!(round.into_opinions().len(), 2);
    }

    #[test]
    fn a_unit_done_before_a_stop_is_not_done_again_unless_a_liar_did_it() {
        let (liar, honest) = (someone(1), someone(2));
        let done_by = BTreeMap::from([(0, honest), (2, liar)]);
        let mut round = Round::new(3, &done_by);
        assert_eq!(round.hand_out(honest, 1.0, &NOTHING), Some(1));
        assert_eq!(round.hand_out(honest, 1.0, &NOTHING), None);
        assert!(round.take_unsaved(|_| true).is_empty(), "their results are already saved");
        assert_eq!(round.take_back_from(liar), [2]);
    }

    #[test]
    fn a_result_is_saved_once_unless_it_changes() {
        let (liar, honest) = (someone(1), someone(2));
        let mut round = round_of(3);
        round.finished(0, result_of(liar));
        round.finished(1, result_of(honest));
        round.finished(2, result_of(honest));
        let mut unsaved = |watched| -> Vec<u32> {
            let results = round.take_unsaved(|unit| unit != watched);
            results.into_iter().map(|(unit, _)| unit).collect()
        };
        assert_eq!(unsaved(2), [0, 1], "someone is still checking the last one");
        assert!(unsaved(2).is_empty());
        round.take_back_from(liar);
        round.finished(0, result_of(honest));
        assert_eq!(round.take_unsaved(|_| true).len(), 2);
    }
}
