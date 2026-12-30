//! Trainings that go on here while their requesters are away.
//!
//! As long as a requester is there, it decides about every round. But each of them comes
//! with instructions, which say how the training goes on. If the requester is switched
//! off, asleep, or without a network, this machine follows them by itself. It keeps what
//! comes out until the requester is back, and `collecting.rs` gives it all.
//!
//! The rules of our owner stay the same. For each round the training waits for its turn
//! like any other unit, and only while this machine is lent.

use std::collections::BTreeMap;
use std::slice;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::sleep;
use tracing::{debug, info};

use crate::best::Search;
use crate::job::{Needs, UnitFile, WorkUnit};
use crate::jobs::Job;
use crate::ledger::TrustedNode;
use crate::metrics;
use crate::net::NodeId;
use crate::node::Node;
use crate::quantity::Size;
use crate::runner::{MachineInfo, Outcome};
use crate::running::{End, Run};
use crate::store::{Reservation, Store};
use crate::units;
use crate::worker;

/// Far more than a requester has use for.
const MOST_ERRANDS: usize = 50;
/// The files that all rounds together may leave until the requester is back. A list of
/// them has to fit in one message.
const MOST_FILES: usize = 30_000;
/// A round that has gone wrong this many times would always do so.
const MOST_FAILURES: u32 = 2;
/// Whoever does not come back for so long may never do.
const LONGEST_TIME_ALONE: Duration = Duration::from_secs(24 * 3600);
/// This machine may not be lent at the moment, or have no room.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(2);
/// What to call the file with what a round has printed.
const PRINTED: &str = "printed";

/// How a training goes on without its requester. They come with each of its rounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instructions {
    /// How many rounds the training has in all.
    pub rounds: u32,
    /// The result that holds the state, from which the next round starts.
    pub state: String,
    /// Which of the states to keep, and when to stop before the last round, if the job
    /// says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<Search>,
}

/// A round that is done, for a requester that may not have it yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoundDone {
    pub round: u32,
    pub machine: MachineInfo,
    /// Without the state, if a later one has taken its place.
    pub results: Vec<UnitFile>,
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Size>,
    /// An `Update` of an empty screen, with all that the round has printed.
    pub printed: UnitFile,
}

/// The trainings that others have left here.
#[derive(Default)]
pub struct Errands(Mutex<BTreeMap<(NodeId, String), Entry>>);

struct Entry {
    errand: Arc<Errand>,
    /// Goes on with it when the requester is away. It stops when this is dropped.
    _task: JoinSet<()>,
}

/// A training that can go on without its requester.
pub struct Errand {
    pub requester: NodeId,
    /// What the requester calls it.
    pub name: String,
    state: watch::Sender<State>,
}

/// How far a training has got here.
struct State {
    instructions: Instructions,
    /// The round that is running, or else the next one.
    unit: WorkUnit,
    run: Option<Arc<Run>>,
    /// The first round that the requester may not have.
    first_unknown: u32,
    /// The rounds from that one on, as far as they are done.
    done: Vec<RoundDone>,
    /// Keeps their files in the store.
    _kept: Option<Reservation>,
    /// How many times in a row the round has gone wrong.
    failures: u32,
    /// Why it does not go on, or what went wrong last.
    problem: Option<String>,
    /// Without the requester, there is nothing more to do.
    is_over: bool,
}

/// What there is for a requester that is back.
pub enum Found {
    /// All that is done is known, and this round is running.
    Running(u32, Arc<Run>),
    /// These rounds are done. If there are no more because something went wrong, this says
    /// what it was.
    Done { rounds: Vec<RoundDone>, problem: Option<String> },
}

impl Instructions {
    /// Missing if the job has no rounds.
    pub fn of(job: &Job) -> Option<Instructions> {
        let (rounds, state) = (job.manifest.rounds(), job.manifest.state()?.to_owned());
        Some(Instructions { rounds, state, search: Search::of(job) })
    }
}

impl Errands {
    /// A round of someone else has started here. If it came with instructions, the training
    /// goes on from now on even without its requester.
    pub fn begin(
        &self,
        node: &Arc<Node>,
        requester: NodeId,
        unit: &WorkUnit,
        run: &Arc<Run>,
    ) -> Option<Arc<Errand>> {
        let makes_sense = |errand: &Instructions| unit.round < errand.rounds;
        let instructions = unit.errand.clone().filter(makes_sense)?;
        let mut list = self.0.lock().unwrap();
        let place = (requester, unit.job.clone());
        let theirs = list.keys().filter(|(other, _)| *other == requester).count();
        if theirs >= MOST_ERRANDS && !list.contains_key(&place) {
            return None;
        }
        let state = watch::Sender::new(State::new(instructions, unit, run.clone()));
        let errand = Arc::new(Errand { requester, name: unit.job.clone(), state });
        let mut task = JoinSet::new();
        task.spawn(look_after(node.clone(), errand.clone()));
        // If there was one from an earlier round, the requester has decided otherwise.
        list.insert(place, Entry { errand: errand.clone(), _task: task });
        Some(errand)
    }

    pub fn find(&self, requester: NodeId, job: &str) -> Option<Arc<Errand>> {
        let list = self.0.lock().unwrap();
        list.get(&(requester, job.to_owned())).map(|entry| entry.errand.clone())
    }

    /// What a requester calls the trainings that it has left here.
    pub fn names_of(&self, requester: NodeId) -> Vec<String> {
        let list = self.0.lock().unwrap();
        let theirs = list.keys().filter(|(other, _)| *other == requester);
        theirs.map(|(_, job)| job.clone()).collect()
    }

    /// Nobody wants this any more. If it is running, it stops.
    pub fn forget(&self, errand: &Arc<Errand>) {
        self.0.lock().unwrap().retain(|_, entry| !Arc::ptr_eq(&entry.errand, errand));
    }

    /// Whoever our owner no longer trusts has nothing to do here any more.
    pub fn keep_only_those_of(&self, trusted: &[TrustedNode]) {
        let is_trusted = |requester| trusted.iter().any(|other| other.id == requester);
        self.0.lock().unwrap().retain(|(requester, _), _| is_trusted(*requester));
    }

    pub fn forget_everything(&self) {
        self.0.lock().unwrap().clear();
    }
}

/// Goes on with a training whenever its requester is out of reach.
async fn look_after(node: Arc<Node>, errand: Arc<Errand>) {
    loop {
        let run = errand.state.borrow().run.clone();
        if let Some(run) = run {
            let end = run.wait_for_the_end().await;
            errand.take_note(&run, end, &node.store);
        }
        if errand.state.borrow().is_over {
            return;
        }
        node.network.wait_until_lost(errand.requester).await;
        if node.network.time_without(errand.requester) > LONGEST_TIME_ALONE {
            errand.stop("nobody came back for a whole day".into());
            return;
        }
        if let Err(reason) = errand.do_next_round(&node).await {
            debug!("cannot go on with the training of {}: {reason:#}", errand.requester);
            sleep(TIME_TO_TRY_AGAIN).await;
        }
    }
}

impl Errand {
    /// Starts the next round, unless the requester is back before this machine has time.
    /// Fails if it is not possible now.
    async fn do_next_round(&self, node: &Arc<Node>) -> Result<()> {
        let unit = self.state.borrow().unit.clone();
        let files = node.store.reserve(&unit.files)?;
        if !node.store.find_missing(&unit.files).await?.is_empty() {
            self.stop("its files had to make room for others".into());
            return Ok(());
        }
        let turn = tokio::select! {
            turn = worker::give_turn(node, self.requester, &unit.needs) => turn?,
            () = node.network.wait_until_connected(self.requester) => return Ok(()),
        };
        let (name, round) = (node.name_of(self.requester), unit.round);
        info!("{name} is away: doing round {round} of its training without it");
        let run = Run::start(node, self.requester, &unit, turn, files);
        self.state.send_modify(|state| state.run = Some(run));
        Ok(())
    }

    /// Takes note of how a round has ended.
    fn take_note(&self, run: &Run, end: End, store: &Store) {
        self.state.send_modify(|state| {
            state.run = None;
            let result = match end {
                // It is not its fault, so it is done again.
                End::TakenBack => return,
                End::Over(Outcome::Failed { reason }) | End::Broken(reason) => Err(anyhow!(reason)),
                End::Over(Outcome::Finished { results, seconds, memory }) => {
                    state.add(run, results, seconds, memory, store)
                }
            };
            if let Err(error) = result {
                state.problem = Some(format!("round {} went wrong: {error:#}", state.unit.round));
                state.failures += 1;
                state.is_over = state.failures >= MOST_FAILURES;
            }
        });
    }

    fn stop(&self, problem: String) {
        self.state.send_modify(|state| {
            state.problem = Some(problem);
            state.is_over = true;
        });
    }

    /// The requester has all the rounds before this one.
    pub fn is_known_until(&self, round: u32) {
        self.state.send_modify(|state| {
            state.first_unknown = state.first_unknown.max(round);
            state.leave_out_what_is_known();
        });
    }

    /// How many rounds are done, with those before it came here.
    pub fn rounds_done(&self) -> u32 {
        self.state.borrow().unit.round
    }

    /// What there is from this round on. Fails if some of it is no longer here, or if the
    /// training has not got that far.
    pub fn since(&self, round: u32) -> Result<Found> {
        let state = self.state.borrow();
        let known = state.first_unknown..=state.unit.round;
        ensure!(known.contains(&round), "it cannot go on from round {round}");
        let rounds = state.done.iter().filter(|done| done.round >= round);
        let rounds: Vec<RoundDone> = rounds.cloned().collect();
        Ok(match &state.run {
            Some(run) if rounds.is_empty() => Found::Running(state.unit.round, run.clone()),
            _ => Found::Done { rounds, problem: state.problem.clone() },
        })
    }

    /// Waits until it is clear what has become of a run that has ended.
    pub async fn wait_until_noted(&self, run: &Arc<Run>) {
        let is_over =
            |state: &State| state.run.as_ref().is_none_or(|current| !Arc::ptr_eq(current, run));
        // This cannot fail, because `self` can still change it.
        let _ = self.state.subscribe().wait_for(is_over).await;
    }
}

impl State {
    fn new(instructions: Instructions, unit: &WorkUnit, run: Arc<Run>) -> State {
        State {
            instructions,
            unit: WorkUnit { errand: None, ..unit.clone() },
            run: Some(run),
            first_unknown: unit.round,
            done: Vec::new(),
            _kept: None,
            failures: 0,
            problem: None,
            is_over: false,
        }
    }

    /// One more round is done. Keeps what it has left, and gets the next one ready.
    fn add(
        &mut self,
        run: &Run,
        results: Vec<UnitFile>,
        seconds: f64,
        memory: Option<Size>,
        store: &Store,
    ) -> Result<()> {
        let (round, name) = (self.unit.round, &self.instructions.state);
        let find = |name: &str| results.iter().find(|file| file.path == name);
        let state = find(name).with_context(|| format!("it did not write its state, {name}"))?;
        let next = units::with_state(&self.unit.files, name, state);
        let metrics = find(metrics::FILE).map(|file| store.path(file.hash));
        let mut search = self.instructions.search.clone();
        let goes_on =
            search.as_mut().is_none_or(|search| search.goes_on_after(round, metrics.as_deref()));

        let mut done = self.done.clone();
        let best = search.as_ref().and_then(Search::best).map(|best| best.round);
        for earlier in &mut done {
            // If this round has gone wrong, the one before it was the last good one.
            let is_last_good = !goes_on && earlier.round + 1 == round;
            if best != Some(earlier.round) && !is_last_good {
                earlier.results.retain(|file| file.path != *name);
            }
        }
        let (printed, _) = run.screen.after(0);
        let (hash, size) = store.add(serde_json::to_vec(&printed)?.as_slice())?;
        let printed = UnitFile { path: PRINTED.into(), hash, size };
        let machine = run.machine.clone();
        done.push(RoundDone { round, machine, results, seconds, memory, printed });

        let kept = store.reserve(&files_of(&done))?;
        (self.done, self._kept) = (done, Some(kept));
        self.instructions.search = search;
        self.is_over = !goes_on || round + 1 >= self.instructions.rounds;
        (self.failures, self.problem) = (0, None);
        if files_of(&self.done).len() > MOST_FILES {
            self.problem = Some("its results are too many files to keep more of them".into());
            self.is_over = true;
        }
        let needs = Needs { files: units::room_for(&next), ..self.unit.needs.clone() };
        let files = next.into();
        self.unit = WorkUnit { round: round + 1, needs, files, ..self.unit.clone() };
        self.leave_out_what_is_known();
        Ok(())
    }

    fn leave_out_what_is_known(&mut self) {
        self.done.retain(|done| done.round >= self.first_unknown);
        if self.done.is_empty() {
            self._kept = None;
        }
    }
}

/// All that has to stay here until someone has these rounds.
fn files_of(rounds: &[RoundDone]) -> Vec<UnitFile> {
    let files = |round: &RoundDone| [&round.results, slice::from_ref(&round.printed)].concat();
    rounds.iter().flat_map(files).collect()
}
