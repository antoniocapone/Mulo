//! Carries a job through, from its manifest to its results.
//!
//! The scheduler asks the workers for turns, hands out the units of each round
//! and puts together what comes back. If it is dropped, everything it started
//! stops, on every machine.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::job::{Manifest, UnitFile, Work, WorkUnit};
use crate::net::NodeId;
use crate::node::Node;
use crate::progress::Progress;
use crate::reduce;
use crate::requester::{self, Answer, Delivery, Failure, GrantedTurn};
use crate::round::Round;
use crate::store::Reservation;

/// At the start of a round, how long to wait for all workers to answer. This
/// lets the fastest machines go first.
const TIME_TO_ANSWER: Duration = Duration::from_millis(300);
/// A worker that fails this many times gets no more units of the job.
const MOST_FAILURES: u32 = 2;
/// Where the units of a round find the state left by the previous one.
const STATE_FOLDER: &str = "in/state/";

struct Scheduler {
    node: Arc<Node>,
    manifest: Manifest,
    /// The name of this job, different every time it is submitted.
    job: String,
    progress: Progress,
    workers: HashMap<NodeId, WorkerStatus>,
    /// Workers that are ready for a unit.
    granted: Vec<GrantedTurn>,
    /// What we are waiting for. Each task ends with one event.
    events: JoinSet<Event>,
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
    speed: Option<f64>,
    failures: u32,
    /// Why it gets no more units of this job.
    excluded: Option<String>,
}

enum Event {
    Answered { worker: NodeId, answer: Result<Answer> },
    Ended { worker: NodeId, unit: u32, result: Result<Delivery, Failure> },
}

/// Runs the job described by a manifest and saves its results in a new folder.
pub async fn run_job(
    node: Arc<Node>,
    manifest: &Path,
    results: &Path,
    progress: Progress,
) -> Result<()> {
    ensure!(
        !results.exists(),
        "{} already exists: delete it, or choose another folder with --results",
        results.display()
    );
    let started = Instant::now();
    let manifest = Manifest::read(manifest)?;
    let files = {
        let (manifest, node) = (manifest.clone(), node.clone());
        tokio::task::spawn_blocking(move || manifest.collect_files(&node.store)).await??
    };
    let _kept = node.store.reserve(&files)?;
    let (mut state, inputs): (Vec<UnitFile>, Vec<UnitFile>) =
        files.into_iter().partition(|file| file.path.starts_with(STATE_FOLDER));
    let mut _state_kept: Reservation;

    let job = format!("{}-{:08x}", manifest.job.name, rand::random::<u32>());
    let rounds = manifest.rounds();
    let work = manifest.work.clone();
    let mut scheduler = Scheduler {
        node: node.clone(),
        manifest,
        job,
        progress: progress.clone(),
        workers: HashMap::new(),
        granted: Vec::new(),
        events: JoinSet::new(),
        changes: node.network.changes(),
        is_stuck: false,
    };
    for round in 0..rounds {
        let units = scheduler.units_of(round, &inputs, &state);
        let deliveries = scheduler.run_round(units).await?;
        match &work {
            Work::Map { .. } => save_units(&node, &deliveries, results, None)?,
            Work::Rounds { state: name, .. } => {
                let folder = results.join(format!("round-{round}"));
                save_units(&node, &deliveries, &folder, Some(name))?;
                let average = average_states(&node, &deliveries, name)?;
                node.store.copy_out(&average, &results.join("state").join(name))?;
                state = vec![average];
                _state_kept = node.store.reserve(&state)?;
                progress.tell(format!("round {round} is done, {} to go", rounds - round - 1));
            }
        }
    }
    progress.tell(format!(
        "done in {} seconds: the results are in {}",
        started.elapsed().as_secs(),
        results.display()
    ));
    Ok(())
}

impl Scheduler {
    fn units_of(&self, round: u32, inputs: &[UnitFile], state: &[UnitFile]) -> Vec<WorkUnit> {
        let units = self.manifest.units_per_round();
        let unit = |unit| WorkUnit {
            job: self.job.clone(),
            unit,
            units,
            round,
            seed: self.manifest.job.seed,
            image: self.manifest.job.image.clone(),
            run: self.manifest.job.run.clone(),
            limits: self.manifest.limits.clone(),
            files: [inputs, state].concat(),
        };
        (0..units).map(unit).collect()
    }

    /// Runs all units of a round and returns what they gave back, in order.
    async fn run_round(&mut self, units: Vec<WorkUnit>) -> Result<Vec<Delivery>> {
        let mut round = Round::new(units);
        let started = tokio::time::Instant::now();
        while !round.is_over() {
            self.ask_for_turns(&round);
            self.say_if_stuck();
            tokio::select! {
                Some(event) = self.events.join_next() => self.handle(event?, &mut round)?,
                Ok(()) = self.changes.changed() => {}
                () = tokio::time::sleep_until(started + TIME_TO_ANSWER), if !self.granted.is_empty() => {}
            }
            let everyone_answered = self.workers.values().all(|worker| !worker.asked);
            if everyone_answered || started.elapsed() >= TIME_TO_ANSWER {
                self.hand_out_units(&mut round);
            }
        }
        Ok(round.into_deliveries())
    }

    /// Asks every worker that could help, one turn at a time.
    fn ask_for_turns(&mut self, round: &Round) {
        let present = self.node.workers();
        // Whoever leaves and comes back later starts afresh.
        self.workers.retain(|worker, status| status.asked || present.contains(worker));
        for worker in present {
            let status = self.workers.entry(worker).or_default();
            // Until a worker says how fast it is, assume the best.
            let is_useful = round.has_work_for(status.speed.unwrap_or(f64::INFINITY));
            if status.asked || status.excluded.is_some() || !is_useful {
                continue;
            }
            status.asked = true;
            let node = self.node.clone();
            let (image, limits) = (self.manifest.job.image.clone(), self.manifest.limits.clone());
            self.events.spawn(async move {
                let answer = match node.talk_to(worker).await {
                    Ok(talk) => requester::ask_for_turn(worker, talk, &image, &limits).await,
                    Err(error) => Err(error),
                };
                Event::Answered { worker, answer }
            });
        }
    }

    /// A job that nobody can run waits for another node to arrive, as a
    /// download in eMule waits for someone who has the file.
    fn say_if_stuck(&mut self) {
        let is_stuck = self.events.is_empty() && self.granted.is_empty();
        if is_stuck && !self.is_stuck {
            self.progress.tell("waiting for a node that can run this job".into());
        }
        self.is_stuck = is_stuck;
    }

    fn handle(&mut self, event: Event, round: &mut Round) -> Result<()> {
        match event {
            Event::Answered { worker, answer } => {
                let status = self.workers.entry(worker).or_default();
                status.asked = false;
                match answer {
                    Ok(Answer::Granted(turn)) => {
                        status.speed = Some(turn.machine.speed);
                        self.granted.push(turn);
                    }
                    Ok(Answer::Refused(reason)) => self.exclude(worker, reason),
                    Err(error) => self.count_failure(worker, &error),
                }
            }
            Event::Ended { unit, result: Ok(delivery), .. } => round.finished(unit, delivery),
            Event::Ended { worker, unit, result: Err(Failure::Unit(reason)) } => {
                let name = self.node.name_of(worker);
                ensure!(round.failed(unit), "unit {unit} failed again, on {name}: {reason}");
                self.progress.tell(format!("unit {unit} failed on {name}, trying again: {reason}"));
            }
            Event::Ended { worker, unit, result: Err(Failure::Worker(error)) } => {
                round.put_back(unit);
                let name = self.node.name_of(worker);
                self.progress.tell(format!("{name} did not finish unit {unit}: {error:#}"));
                self.count_failure(worker, &error);
            }
        }
        Ok(())
    }

    fn count_failure(&mut self, worker: NodeId, error: &anyhow::Error) {
        let status = self.workers.entry(worker).or_default();
        status.failures += 1;
        if status.failures >= MOST_FAILURES {
            self.exclude(worker, format!("it failed {MOST_FAILURES} times: {error:#}"));
        }
    }

    fn describe(&self, unit: &WorkUnit) -> String {
        match self.manifest.work {
            Work::Map { .. } => format!("unit {}", unit.unit),
            Work::Rounds { .. } => format!("round {}, unit {}", unit.round, unit.unit),
        }
    }

    fn exclude(&mut self, worker: NodeId, reason: String) {
        let name = self.node.name_of(worker);
        self.progress.tell(format!("not using {name}: {reason}"));
        self.workers.entry(worker).or_default().excluded = Some(reason);
    }

    /// Gives a unit to each worker that is ready, the fastest first. Turns
    /// that are not needed are dropped, which frees the worker.
    fn hand_out_units(&mut self, round: &mut Round) {
        let mut turns = std::mem::take(&mut self.granted);
        turns.sort_by(|a, b| b.machine.speed.total_cmp(&a.machine.speed));
        for turn in turns {
            let Some(unit) = round.hand_out(turn.machine.speed) else { continue };
            let worker = turn.worker;
            let label = format!("{} on {}", self.describe(&unit), self.node.name_of(worker));
            self.progress.tell(format!("{label}: started ({})", turn.machine.device.name()));

            let (node, progress) = (self.node.clone(), self.progress.clone());
            self.events.spawn(async move {
                let show = |line| progress.tell(format!("{label}: {line}"));
                let result = turn.run(&unit, &node.store, show).await;
                Event::Ended { worker, unit: unit.unit, result }
            });
        }
    }
}

/// Saves the results of each unit in its own folder. The state is left out,
/// because it only matters once averaged.
fn save_units(
    node: &Node,
    deliveries: &[Delivery],
    folder: &Path,
    state: Option<&String>,
) -> Result<()> {
    for (unit, delivery) in deliveries.iter().enumerate() {
        let folder: PathBuf = folder.join(format!("unit-{unit}"));
        for file in &delivery.results {
            if Some(&file.path) != state {
                node.store.copy_out(file, &folder.join(file.safe_path()?))?;
            }
        }
    }
    Ok(())
}

/// Combines the states of a round into the one that the next round starts from.
fn average_states(node: &Node, deliveries: &[Delivery], name: &str) -> Result<UnitFile> {
    let mut states = Vec::new();
    for (unit, delivery) in deliveries.iter().enumerate() {
        let state = delivery.results.iter().find(|file| file.path == name);
        states.push(state.with_context(|| format!("unit {unit} did not write its state, {name}"))?);
    }
    let (hash, size) = match states.as_slice() {
        [only] => (only.hash, only.size),
        _ => {
            let contents = states.iter().map(|state| node.store.read(state.hash));
            let average = reduce::average(&contents.collect::<Result<Vec<_>>>()?)?;
            node.store.add(average.as_slice())?
        }
    };
    Ok(UnitFile { path: format!("{STATE_FOLDER}{name}"), hash, size })
}
