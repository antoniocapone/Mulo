//! Runs the units of a job on the machines that are available.
//!
//! The scheduler asks the workers for turns, hands out the units of a round,
//! and makes sure that what comes back is right. If it is dropped, everything
//! it started stops, on every machine.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::audit::{self, Audit, Opinion, Verdict};
use crate::job::{Manifest, Work, WorkUnit};
use crate::net::NodeId;
use crate::node::Node;
use crate::progress::Progress;
use crate::requester::{self, Answer, Delivery, Failure, GrantedTurn};
use crate::round::Round;
use crate::runner::MachineInfo;
use crate::verify;

/// Machines that are free answer in this time. At the start of a round we wait
/// for all of them, so that the fastest go first.
const TIME_TO_ANSWER: Duration = Duration::from_millis(300);
/// A worker that fails this many times in a row gets no more units of the job.
const MOST_FAILURES: u32 = 2;

pub struct Scheduler {
    node: Arc<Node>,
    manifest: Manifest,
    progress: Progress,
    workers: HashMap<NodeId, WorkerStatus>,
    /// Those that gave a wrong result. They get nothing more from this job.
    liars: HashSet<NodeId>,
    /// Whether repeating units helps to find who is wrong. It does not if the
    /// job gives a different result every time.
    repeating_helps: bool,
    /// What the other machines did for this job.
    helpers: BTreeMap<NodeId, Help>,

    /// The answers that we are waiting for, after asking for a turn.
    answers: JoinSet<(NodeId, Result<Answer>)>,
    /// Workers that are ready for a unit.
    granted: Vec<GrantedTurn>,
    /// Reports when nodes arrive or leave.
    changes: watch::Receiver<()>,
    /// Nobody can run this job, and we have already said so.
    is_stuck: bool,
}

#[derive(Default)]
struct WorkerStatus {
    /// We are waiting for this worker to give us a turn.
    asked: bool,
    /// Known once it has given us the first turn.
    machine: Option<MachineInfo>,
    /// How many times in a row it has failed.
    failures: u32,
    /// It gets no more units of this job, unless it leaves and comes back.
    excluded: bool,
}

#[derive(Default)]
struct Help {
    units: u32,
    /// How many of them another machine repeated, with the same result.
    confirmed: u32,
}

/// The round that is under way. Dropping it stops the units still running.
struct CurrentRound {
    round: Round,
    audit: Audit,
    runs: JoinSet<Result<EndOfRun>>,
    started: Instant,
    /// When the last unit ended.
    last_end: Instant,
}

struct EndOfRun {
    worker: NodeId,
    unit: WorkUnit,
    result: Result<Delivery, Failure>,
}

impl Scheduler {
    pub fn new(node: Arc<Node>, manifest: Manifest, progress: Progress) -> Scheduler {
        Scheduler {
            manifest,
            progress,
            workers: HashMap::new(),
            liars: HashSet::new(),
            repeating_helps: true,
            helpers: BTreeMap::new(),
            answers: JoinSet::new(),
            granted: Vec::new(),
            changes: node.network.changes(),
            is_stuck: false,
            node,
        }
    }

    /// Runs all units of a round and returns what they gave back, in order.
    pub async fn run_round(&mut self, units: Vec<WorkUnit>) -> Result<Vec<Delivery>> {
        let mut current = CurrentRound {
            round: Round::new(units),
            audit: Audit::new(self.node.id, self.manifest.verify.tolerance.is_some()),
            runs: JoinSet::new(),
            started: Instant::now(),
            last_end: Instant::now(),
        };
        while !self.is_finished(&current) {
            self.ask_for_turns(&current);
            self.say_if_stuck(&current);
            self.wait_for_something(&mut current).await?;
            self.hand_out_units(&mut current);
        }

        for (unit, opinions) in current.audit.disputes() {
            let (label, names) = (self.describe(unit), self.names_of(opinions));
            self.progress
                .tell(format!("{label}: {names} disagree, and nobody can say who is right"));
            self.repeating_helps = false;
        }
        Ok(current.round.into_deliveries())
    }

    /// Whether every unit has a result, and nobody is giving a second opinion
    /// or could start right now.
    fn is_finished(&self, current: &CurrentRound) -> bool {
        let is_free = |(worker, status): (&NodeId, &WorkerStatus)| {
            self.is_welcome(*worker) && current.audit.has_work_for(*worker, status.machine.as_ref())
        };
        let is_too_late = Instant::now() >= current.last_end + TIME_TO_ANSWER;
        current.round.is_over()
            && !current.audit.is_under_way()
            && (is_too_late || !self.workers.iter().any(is_free))
    }

    fn is_welcome(&self, worker: NodeId) -> bool {
        let is_excluded = self.workers.get(&worker).is_some_and(|status| status.excluded);
        !is_excluded && !self.liars.contains(&worker)
    }

    /// Asks every worker that could help, one turn at a time.
    fn ask_for_turns(&mut self, current: &CurrentRound) {
        let present = self.node.workers();
        // Whoever leaves and comes back later starts afresh.
        self.workers.retain(|worker, status| status.asked || present.contains(worker));
        for worker in present {
            let is_welcome = self.is_welcome(worker);
            let status = self.workers.entry(worker).or_default();
            let machine = status.machine.as_ref();
            // Until a worker says how fast it is, assume the best.
            let speed = machine.map_or(f64::INFINITY, |machine| machine.speed);
            let is_useful =
                current.round.has_work_for(speed) || current.audit.has_work_for(worker, machine);
            if status.asked || !is_welcome || !is_useful {
                continue;
            }
            status.asked = true;
            let node = self.node.clone();
            let (image, limits) = (self.manifest.job.image.clone(), self.manifest.limits.clone());
            self.answers.spawn(async move {
                let answer = match node.talk_to(worker).await {
                    Ok(talk) => requester::ask_for_turn(worker, talk, &image, &limits).await,
                    Err(error) => Err(error),
                };
                (worker, answer)
            });
        }
    }

    /// A job that nobody can run waits for another node to arrive, as a
    /// download in eMule waits for someone who has the file.
    fn say_if_stuck(&mut self, current: &CurrentRound) {
        let is_anything_going_on =
            !self.answers.is_empty() || !self.granted.is_empty() || !current.runs.is_empty();
        let is_stuck = !is_anything_going_on && !current.round.is_over();
        if is_stuck && !self.is_stuck {
            self.progress.tell("waiting for a node that can run this job".into());
        }
        self.is_stuck = is_stuck;
    }

    /// Waits for an answer, a result, a change among the nodes, or for the
    /// time to go on.
    async fn wait_for_something(&mut self, current: &mut CurrentRound) -> Result<()> {
        let is_holding_turns = !self.granted.is_empty();
        let may_be_finished = current.round.is_over() && !current.audit.is_under_way();
        tokio::select! {
            Some(answer) = self.answers.join_next() => {
                let (worker, answer) = answer?;
                self.handle_answer(worker, answer);
            }
            Some(end) = current.runs.join_next() => {
                current.last_end = Instant::now();
                self.handle_end(end??, current).await?;
            }
            Ok(()) = self.changes.changed() => {}
            () = tokio::time::sleep_until(current.started + TIME_TO_ANSWER), if is_holding_turns => {}
            () = tokio::time::sleep_until(current.last_end + TIME_TO_ANSWER), if may_be_finished => {}
        }
        Ok(())
    }

    fn handle_answer(&mut self, worker: NodeId, answer: Result<Answer>) {
        let status = self.workers.entry(worker).or_default();
        status.asked = false;
        match answer {
            Ok(Answer::Granted(turn)) => {
                status.machine = Some(turn.machine.clone());
                self.granted.push(turn);
            }
            Ok(Answer::Refused(reason)) => self.exclude(worker, &reason),
            Err(error) => self.count_failure(worker, &error),
        }
    }

    /// Gives a unit to each worker that is ready, the fastest first. Turns
    /// that are not needed are dropped, which frees the worker.
    fn hand_out_units(&mut self, current: &mut CurrentRound) {
        let is_early = Instant::now() < current.started + TIME_TO_ANSWER;
        if is_early && !self.answers.is_empty() {
            return;
        }
        let mut turns = std::mem::take(&mut self.granted);
        turns.sort_by(|a, b| b.machine.speed.total_cmp(&a.machine.speed));
        for turn in turns.into_iter().filter(|turn| self.is_welcome(turn.worker)) {
            // Second opinions come first: the sooner a liar is found, the less
            // there is to do again.
            if let Some(unit) = current.audit.hand_out(turn.worker, &turn.machine) {
                self.start(unit, turn, "repeating it, to compare the results", current);
            } else if let Some(unit) = current.round.hand_out(turn.worker, turn.machine.speed) {
                let repeat = self.should_be_repeated(turn.worker);
                current.audit.first_run(&unit, turn.worker, &turn.machine, repeat);
                self.start(unit, turn, "started", current);
            }
        }
    }

    /// Decides whether someone else will repeat the unit that this worker is
    /// about to run. The worker never gets to know.
    fn should_be_repeated(&self, worker: NodeId) -> bool {
        let (confirmed, _) = self.node.ledger.reliability(worker).unwrap_or_default();
        let chance = verify::chance_of_repeating(confirmed, self.manifest.verify.replicate);
        worker != self.node.id && self.repeating_helps && rand::random::<f64>() < chance
    }

    fn start(&self, unit: WorkUnit, turn: GrantedTurn, what: &str, current: &mut CurrentRound) {
        let label = format!("{} on {}", self.describe(&unit), self.node.name_of(turn.worker));
        self.progress.tell(format!("{label}: {what} ({})", turn.machine.device.name()));

        let progress = self.progress.clone();
        let show = move |line| progress.tell(format!("{label}: {line}"));
        let check = self.manifest.verify.check.clone();
        current.runs.spawn(run_and_check(self.node.clone(), turn, unit, check, show));
    }

    async fn handle_end(&mut self, end: EndOfRun, current: &mut CurrentRound) -> Result<()> {
        let EndOfRun { worker, unit, result } = end;
        let (label, name) = (self.describe(&unit), self.node.name_of(worker));
        match result {
            // Its units already belong to others.
            _ if self.liars.contains(&worker) => return Ok(()),
            Ok(delivery) => {
                self.workers.entry(worker).or_default().failures = 0;
                if worker != self.node.id {
                    self.helpers.entry(worker).or_default().units += 1;
                }
                let opinion = Opinion { worker, delivery };
                current.round.finished(unit.unit, opinion.clone());
                if let Some(opinions) = current.audit.hear(unit.unit, opinion) {
                    self.compare(&unit, opinions, current).await?;
                }
                return Ok(());
            }
            Err(Failure::Unit(reason)) => {
                let try_again = current.round.deserves_another_attempt(unit.unit, worker);
                ensure!(try_again, "{label} failed again, on {name}: {reason}");
                self.progress.tell(format!("{label} failed on {name}, trying again: {reason}"));
            }
            Err(Failure::Worker(error)) => {
                self.progress.tell(format!("{name} failed to do {label}: {error:#}"));
                self.count_failure(worker, &error);
            }
        }
        current.round.put_back(unit.unit, worker);
        current.audit.withdraw(unit.unit, worker);
        Ok(())
    }

    /// Compares what several machines gave back for the same unit.
    async fn compare(
        &mut self,
        unit: &WorkUnit,
        opinions: Vec<Opinion>,
        current: &mut CurrentRound,
    ) -> Result<()> {
        let us = self.node.id;
        let (label, names) = (self.describe(unit), self.names_of(&opinions));
        let ours = opinions.iter().find(|opinion| opinion.worker == us).cloned();
        let (tolerance, store) = (self.manifest.verify.tolerance, self.node.store.clone());
        let judge = move || audit::judge(&opinions, us, tolerance, &store);
        match tokio::task::spawn_blocking(judge).await?? {
            Verdict::Settled { right, wrong } => {
                current.audit.close(unit.unit);
                current.round.confirm(unit.unit, right[0].clone());
                for Opinion { worker, .. } in right.iter().filter(|right| right.worker != us) {
                    self.node.ledger.record_confirmed(*worker)?;
                    self.helpers.entry(*worker).or_default().confirmed += 1;
                }
                for liar in wrong.into_iter().filter(|worker| *worker != us) {
                    self.expose(liar, &label, current)?;
                }
            }
            Verdict::Disputed => {
                self.progress.tell(format!(
                    "{label}: {names} got different results, so it runs once more to see who is \
                     wrong"
                ));
                // Until then, what we did ourselves is the best we have.
                if let Some(ours) = ours {
                    current.round.confirm(unit.unit, ours);
                }
            }
            Verdict::NotRepeatable => {
                self.progress.tell(format!(
                    "{label} gives a different result every time, so nobody can tell whether \
                     others compute this job honestly. Give its random choices a seed, and do not \
                     save times or dates"
                ));
                self.repeating_helps = false;
                current.audit = Audit::new(us, false);
            }
        }
        Ok(())
    }

    /// A worker gave a wrong result, so nothing else it did can be believed.
    fn expose(&mut self, liar: NodeId, label: &str, current: &mut CurrentRound) -> Result<()> {
        self.liars.insert(liar);
        self.helpers.remove(&liar);
        self.node.ledger.record_wrong(liar)?;
        current.audit.forget(liar);
        let again = match current.round.take_back_from(liar) {
            0 => String::new(),
            units => format!(", and others do {units} of its units again"),
        };
        self.progress.tell(format!(
            "{} gave a wrong result for {label}: others agree on a different one. It gets nothing \
             more from this job{again}",
            self.node.name_of(liar)
        ));
        Ok(())
    }

    fn count_failure(&mut self, worker: NodeId, error: &anyhow::Error) {
        let status = self.workers.entry(worker).or_default();
        status.failures += 1;
        if status.failures >= MOST_FAILURES {
            self.exclude(worker, &format!("it failed {MOST_FAILURES} times in a row: {error:#}"));
        }
    }

    fn exclude(&mut self, worker: NodeId, reason: &str) {
        let status = self.workers.entry(worker).or_default();
        if !status.excluded {
            status.excluded = true;
            self.progress.tell(format!("not using {}: {reason}", self.node.name_of(worker)));
        }
    }

    /// Says what the other machines did for this job.
    pub fn tell_who_helped(&self) {
        for (worker, Help { units, confirmed }) in &self.helpers {
            let name = self.node.name_of(*worker);
            self.progress
                .tell(format!("{name}: {units} units, {confirmed} confirmed by another machine"));
        }
    }

    fn describe(&self, unit: &WorkUnit) -> String {
        match self.manifest.work {
            Work::Map { .. } => format!("unit {}", unit.unit),
            Work::Rounds { .. } => format!("round {}, unit {}", unit.round, unit.unit),
        }
    }

    fn names_of(&self, opinions: &[Opinion]) -> String {
        let names = opinions.iter().map(|opinion| self.node.name_of(opinion.worker));
        names.collect::<Vec<_>>().join(" and ")
    }
}

/// Runs a unit on a worker. If the job has a check of its own, it must accept
/// the result, unless we made it ourselves.
async fn run_and_check(
    node: Arc<Node>,
    turn: GrantedTurn,
    unit: WorkUnit,
    check: Option<Vec<String>>,
    show: impl Fn(String),
) -> Result<EndOfRun> {
    let worker = turn.worker;
    let check = check.filter(|_| worker != node.id);
    let mut result = turn.run(&unit, &node.store, show).await;
    if let Ok(delivery) = &result {
        if delivery.results.is_empty() {
            result = Err(Failure::Unit("it wrote nothing to /out".into()));
        } else if let Some(check) = check
            && let Some(fault) = verify::find_fault(&node, &check, &unit, delivery).await?
        {
            result = Err(Failure::Worker(anyhow!("the job's check refuses it: {fault}")));
        }
    }
    Ok(EndOfRun { worker, unit, result })
}
