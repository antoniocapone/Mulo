//! Second opinions: some units are run by two machines, to see if they agree.
//!
//! This is only bookkeeping, like `round.rs`. `scheduler.rs` talks to the
//! workers, and `compare.rs` decides whether two results are the same.

use anyhow::Result;
use rand::seq::IteratorRandom;

use crate::compare;
use crate::job::WorkUnit;
use crate::net::NodeId;
use crate::requester::Delivery;
use crate::runner::MachineInfo;
use crate::store::Store;

/// So many units at most, for each kind of machine, wait for a second opinion
/// at the same time.
const MOST_CASES: usize = 8;
/// If this many results all differ, the fault is not in the machines.
const MOST_OPINIONS: usize = 4;
/// A round waits for the second opinions that are under way. A machine of
/// another kind gives one only if it is at most this many times slower…
const MOST_TIMES_SLOWER: f64 = 4.0;
/// …or if it needs less than these seconds.
const SHORT_WAIT: f64 = 10.0;

/// What one machine says is the result of a unit.
#[derive(Clone)]
pub struct Opinion {
    pub worker: NodeId,
    pub delivery: Delivery,
}

pub struct Audit {
    cases: Vec<Case>,
    /// The node that sent the job.
    us: NodeId,
    /// Whether machines of different kinds can be compared.
    any_kind: bool,
}

/// A unit that is run more than once.
struct Case {
    unit: WorkUnit,
    /// The machine that got the unit first.
    machine: MachineInfo,
    /// Everyone who got the unit, even those that did not finish.
    given_to: Vec<NodeId>,
    running: Vec<NodeId>,
    opinions: Vec<Opinion>,
}

/// What comes out of comparing some opinions.
pub enum Verdict {
    /// At least two are the same, and these are the others.
    Settled { right: Vec<Opinion>, wrong: Vec<NodeId> },
    /// They differ, which does not say yet who is wrong.
    Disputed,
    /// The job gives a different result every time, and nobody is wrong.
    NotRepeatable,
}

impl Audit {
    pub fn new(us: NodeId, any_kind: bool) -> Audit {
        Audit { cases: Vec::new(), us, any_kind }
    }

    /// Takes note of who is about to run a unit, other than as a second
    /// opinion. `repeat` says whether someone else should run it too.
    pub fn first_run(
        &mut self,
        unit: &WorkUnit,
        worker: NodeId,
        machine: &MachineInfo,
        repeat: bool,
    ) {
        if let Some(position) = self.cases.iter().position(|case| case.unit.unit == unit.unit) {
            // It is to do again because a liar did it first, but someone else
            // has already said something about it.
            if self.can_help(&self.cases[position], worker, Some(machine)) {
                self.cases[position].give_to(worker);
            }
            return;
        }
        let same_kind = self.cases.iter().filter(|case| case.machine.kind == machine.kind);
        if repeat && same_kind.count() < MOST_CASES {
            self.cases.push(Case {
                unit: unit.clone(),
                machine: machine.clone(),
                given_to: vec![worker],
                running: vec![worker],
                opinions: Vec::new(),
            });
        }
    }

    /// Whether this worker can give an opinion that is missing. Until it says
    /// what machine it is, assume that it can.
    pub fn has_work_for(&self, worker: NodeId, machine: Option<&MachineInfo>) -> bool {
        self.cases.iter().any(|case| self.can_help(case, worker, machine))
    }

    /// Picks a unit for this worker to repeat. It does so at random, so that
    /// nobody can foresee which units are checked.
    pub fn hand_out(&mut self, worker: NodeId, machine: &MachineInfo) -> Option<WorkUnit> {
        let suitable = (0..self.cases.len())
            .filter(|position| self.can_help(&self.cases[*position], worker, Some(machine)));
        let chosen = suitable.choose(&mut rand::rng())?;
        self.cases[chosen].give_to(worker);
        Some(self.cases[chosen].unit.clone())
    }

    fn can_help(&self, case: &Case, worker: NodeId, machine: Option<&MachineInfo>) -> bool {
        // The second run may go along with the first. Then, one at a time.
        let is_wanted = case.running.is_empty() || case.running.len() + case.opinions.len() < 2;
        // To settle a dispute we even repeat our own work: if our two results
        // differ, there is nobody to blame.
        let most_times = if worker == self.us && case.is_disputed() { 2 } else { 1 };
        let times = case.given_to.iter().filter(|given| **given == worker).count();
        let is_suitable = machine.is_none_or(|machine| self.is_comparable(case, machine));
        is_wanted && times < most_times && is_suitable
    }

    fn is_comparable(&self, case: &Case, machine: &MachineInfo) -> bool {
        if machine.kind == case.machine.kind {
            return true;
        }
        let is_fast = machine.speed * MOST_TIMES_SLOWER >= case.machine.speed;
        let work = case.opinions.first().map(|opinion| opinion.delivery.work);
        let is_short = work.is_some_and(|work| work / machine.speed < SHORT_WAIT);
        self.any_kind && (is_fast || is_short)
    }

    /// Whether a unit is still waiting for a second opinion.
    pub fn is_watching(&self, unit: u32) -> bool {
        self.cases.iter().any(|case| case.unit.unit == unit)
    }

    /// Whether someone is giving a second opinion right now.
    pub fn is_under_way(&self) -> bool {
        self.cases.iter().any(|case| !case.running.is_empty())
    }

    /// Takes note of a result. Returns all results of the unit once there are
    /// enough to compare.
    pub fn hear(&mut self, unit: u32, opinion: Opinion) -> Option<Vec<Opinion>> {
        let case = self.cases.iter_mut().find(|case| case.unit.unit == unit)?;
        // Some results cannot be compared: see `first_run`.
        let position = case.running.iter().position(|worker| *worker == opinion.worker)?;
        case.running.remove(position);
        case.opinions.push(opinion);
        (case.is_disputed() && case.running.is_empty()).then(|| case.opinions.clone())
    }

    /// Takes note that a worker did not finish.
    pub fn withdraw(&mut self, unit: u32, worker: NodeId) {
        for case in self.cases.iter_mut().filter(|case| case.unit.unit == unit) {
            case.running.retain(|running| *running != worker);
        }
        self.close_pointless_cases();
    }

    /// Forgets everything that a liar said or was about to say.
    pub fn forget(&mut self, liar: NodeId) {
        for case in &mut self.cases {
            case.running.retain(|worker| *worker != liar);
            case.opinions.retain(|opinion| opinion.worker != liar);
        }
        self.close_pointless_cases();
    }

    /// Our own work needs no second opinion.
    fn close_pointless_cases(&mut self) {
        self.cases.retain(|case| {
            let speakers = case.opinions.iter().map(|opinion| &opinion.worker);
            speakers.chain(&case.running).any(|worker| *worker != self.us)
        });
    }

    /// There is nothing more to find out about a unit.
    pub fn close(&mut self, unit: u32) {
        self.cases.retain(|case| case.unit.unit != unit);
    }

    /// The units on which the machines still disagree.
    pub fn disputes(&self) -> impl Iterator<Item = (&WorkUnit, &[Opinion])> {
        let disputed = self.cases.iter().filter(|case| case.is_disputed());
        disputed.map(|case| (&case.unit, case.opinions.as_slice()))
    }
}

impl Case {
    fn give_to(&mut self, worker: NodeId) {
        self.given_to.push(worker);
        self.running.push(worker);
    }

    /// A case with two equal opinions is closed at once, so if there are two
    /// they differ.
    fn is_disputed(&self) -> bool {
        self.opinions.len() > 1
    }
}

/// Compares the results that several machines gave for the same unit. The
/// largest group that agrees is right.
pub fn judge(
    opinions: &[Opinion],
    us: NodeId,
    tolerance: Option<f64>,
    store: &Store,
) -> Result<Verdict> {
    let (mut right, mut wrong) = (Vec::new(), Vec::new());
    for candidate in opinions {
        let (mut same, mut different) = (Vec::new(), Vec::new());
        for opinion in opinions {
            let results = &opinion.delivery.results;
            if compare::agree(&candidate.delivery.results, results, tolerance, store)? {
                same.push(opinion.clone());
            } else {
                different.push(opinion.worker);
            }
        }
        if same.len() > right.len() {
            (right, wrong) = (same, different);
        }
    }

    let ours = opinions.iter().filter(|opinion| opinion.worker == us).count();
    Ok(if right.len() > 1 {
        Verdict::Settled { right, wrong }
    } else if ours > 1 || opinions.len() >= MOST_OPINIONS {
        Verdict::NotRepeatable
    } else {
        Verdict::Disputed
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Device;
    use crate::quantity::Size;
    use crate::round::tests::{someone, unit};

    /// Our own machine is number 0.
    fn audit(any_kind: bool) -> Audit {
        Audit::new(someone(0), any_kind)
    }

    fn machine(kind: &str, speed: f64) -> MachineInfo {
        MachineInfo { device: Device::Cpu, kind: kind.into(), speed }
    }

    fn opinion(worker: u8, work: f64) -> Opinion {
        let mut delivery = Delivery::default();
        delivery.work = work;
        Opinion { worker: someone(worker), delivery }
    }

    #[test]
    fn a_unit_is_repeated_once_by_someone_else() {
        let (mut audit, pc) = (audit(false), machine("pc", 1.0));
        audit.first_run(&unit(0), someone(1), &pc, true);
        assert!(audit.hand_out(someone(1), &pc).is_none(), "it cannot check itself");
        assert!(audit.hand_out(someone(2), &pc).is_some());
        assert!(audit.hand_out(someone(3), &pc).is_none(), "two are enough");

        assert!(audit.hear(0, opinion(2, 1.0)).is_none());
        assert_eq!(audit.hear(0, opinion(1, 1.0)).unwrap().len(), 2);
    }

    #[test]
    fn only_a_job_with_a_tolerance_compares_different_kinds_of_machine() {
        let (pc, mac) = (machine("pc", 1.0), machine("mac", 1.0));
        for any_kind in [false, true] {
            let mut audit = audit(any_kind);
            audit.first_run(&unit(0), someone(1), &pc, true);
            assert_eq!(audit.hand_out(someone(2), &mac).is_some(), any_kind);
        }
    }

    #[test]
    fn a_much_slower_machine_repeats_only_what_does_not_take_long() {
        let (fast, slow) = (machine("fast", 100.0), machine("slow", 1.0));
        for (work, is_short) in [(5.0, true), (500.0, false)] {
            let mut audit = audit(true);
            audit.first_run(&unit(0), someone(1), &fast, true);
            assert!(!audit.has_work_for(someone(2), Some(&slow)), "nobody knows how long it takes");
            audit.hear(0, opinion(1, work));
            assert_eq!(audit.has_work_for(someone(2), Some(&slow)), is_short);
        }
    }

    #[test]
    fn our_own_machine_runs_a_unit_again_to_settle_a_dispute() {
        let (mut audit, pc) = (audit(false), machine("pc", 1.0));
        audit.first_run(&unit(0), someone(1), &pc, true);
        audit.hand_out(someone(0), &pc).unwrap();
        audit.hear(0, opinion(0, 1.0));
        assert!(!audit.has_work_for(someone(0), Some(&pc)), "there is no dispute yet");
        audit.hear(0, opinion(1, 1.0));
        assert!(!audit.has_work_for(someone(1), Some(&pc)), "others are not believed twice");
        assert!(audit.has_work_for(someone(0), Some(&pc)));
    }

    #[test]
    fn once_a_liar_is_found_nobody_repeats_our_own_work() {
        let (mut audit, pc) = (audit(false), machine("pc", 1.0));
        audit.first_run(&unit(0), someone(1), &pc, true);
        audit.hand_out(someone(0), &pc).unwrap();
        audit.forget(someone(1));
        assert!(!audit.is_under_way());
        assert!(!audit.has_work_for(someone(2), Some(&pc)));
    }

    #[test]
    fn a_result_from_another_kind_of_machine_is_not_compared() {
        let (mut audit, pc) = (audit(false), machine("pc", 1.0));
        audit.first_run(&unit(0), someone(1), &pc, true);
        audit.hand_out(someone(2), &pc).unwrap();
        // The first machine leaves, and one of another kind takes its place.
        audit.withdraw(0, someone(1));
        audit.first_run(&unit(0), someone(3), &machine("mac", 1.0), true);
        assert!(audit.hear(0, opinion(3, 1.0)).is_none());
        assert!(audit.hear(0, opinion(2, 1.0)).is_none());
        assert_eq!(audit.disputes().count(), 0);
    }

    #[test]
    fn the_majority_is_right_and_a_job_that_always_changes_blames_nobody() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().into(), Size::gigabytes(1)).unwrap();
        // Each pair is a machine and what it answered.
        let judge = |answers: &[(u8, &str)]| {
            let opinion = |(worker, answer): &(u8, &str)| {
                let (hash, size) = store.add(answer.as_bytes()).unwrap();
                let mut opinion = opinion(*worker, 1.0);
                opinion.delivery.results =
                    vec![crate::job::UnitFile { path: "answer.json".into(), hash, size }];
                opinion
            };
            let opinions: Vec<Opinion> = answers.iter().map(opinion).collect();
            match judge(&opinions, someone(0), None, &store).unwrap() {
                Verdict::Settled { wrong, .. } => format!("{} wrong", wrong.len()),
                Verdict::Disputed => "disputed".into(),
                Verdict::NotRepeatable => "not repeatable".into(),
            }
        };
        assert_eq!(judge(&[(1, "a"), (2, "a")]), "0 wrong");
        assert_eq!(judge(&[(1, "a"), (2, "b")]), "disputed");
        assert_eq!(judge(&[(1, "a"), (2, "b"), (3, "b")]), "1 wrong");
        // Two liars that do not know each other.
        assert_eq!(judge(&[(1, "a"), (2, "b"), (3, "c")]), "disputed");
        assert_eq!(judge(&[(1, "a"), (2, "b"), (3, "c"), (4, "c")]), "2 wrong");
        assert_eq!(judge(&[(1, "a"), (2, "b"), (3, "c"), (4, "d")]), "not repeatable");
        assert_eq!(judge(&[(1, "a"), (0, "b"), (0, "c")]), "not repeatable");
    }
}
