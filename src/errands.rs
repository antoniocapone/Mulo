//! Jobs that go on here while their requesters are away.
//!
//! As long as a requester is there, it decides about every round. But each of them comes
//! with instructions, which say how the job goes on. If the requester is switched
//! off, asleep, or without a network, this machine follows them by itself. It keeps what
//! comes out until the requester is back, and `collecting.rs` gives it all. In the
//! meantime `notebook.rs` remembers it, so this machine can start again.
//!
//! Most of these jobs are trainings. One without rounds has independent units instead. Here
//! they are done one after the other, so for this file they are rounds too.
//!
//! A job that waits for its turn here comes even before its first round, as `entrusting.rs`
//! says. Those of the same requester go on in the order that it wants. One may need what
//! another one leaves, as `awaited.rs` says, and then it begins when the other is done.
//!
//! The rules of our owner stay the same. For each round the job waits for its turn
//! like any other unit, and only while this machine is lent. Our owner also says for how
//! long it may go on alone.

use std::collections::BTreeMap;
use std::future::pending;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{mem, slice};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

use crate::availability::time_since;
use crate::awaited::{self, AwaitedInput};
use crate::best::{BestRound, Outlook, Search};
use crate::job::{MOST_UNITS, Needs, UnitFile, WorkUnit};
use crate::jobs::Job;
use crate::ledger::TrustedNode;
use crate::metrics;
use crate::net::NodeId;
use crate::node::Node;
use crate::notebook::{Note, Notebook};
use crate::quantity::Alone;
use crate::runner::{MachineInfo, Outcome, Took};
use crate::running::{End, Run};
use crate::saving::{self, BEST, LAST};
use crate::store::{FileHash, Reservation, Store};
use crate::units::{self, files_for};
use crate::worker;

/// Far more than a requester has use for.
const MOST_ERRANDS: usize = 50;
/// The files that all rounds together may leave until the requester is back. A list of
/// them has to fit in one message.
const MOST_FILES: usize = 30_000;
/// A round that has gone wrong this many times would always do so.
const MOST_FAILURES: u32 = 2;
/// Whoever does not collect its results for a month does not want them.
const LONGEST_STAY: Duration = Duration::from_secs(30 * 24 * 3600);
/// The clock may jump, for example when this computer has slept.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(10 * 60);
/// This machine may not be lent at the moment, or have no room.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(2);
/// If another training of the same requester comes first, this one looks again after this.
const TIME_TO_LET_OTHERS_GO: Duration = Duration::from_millis(200);
/// The files that are needed again must not seem older than those that nobody needs.
const TIME_BETWEEN_USES: Duration = Duration::from_secs(5 * 60);
/// What to call the file with what a round has printed.
const PRINTED: &str = "printed";

/// How a job goes on without its requester. They come with each of its rounds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instructions {
    /// How many rounds the job has in all.
    pub rounds: u32,
    /// The result that holds the state, from which the next round starts. Missing if they
    /// are independent units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Which of the states to keep, and when to stop before the last round, if the job
    /// says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<Search>,
    /// The state of the best round so far, if another job waits for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best: Option<UnitFile>,
    /// The inputs of which each independent unit gets only a part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub divide: Vec<String>,
    /// The inputs that other jobs of the same requester make here. Until they are done, this
    /// one has to wait.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaited: Vec<AwaitedInput>,
}

/// A round that is done, for a requester that may not have it yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoundDone {
    pub round: u32,
    pub machine: MachineInfo,
    /// Without the state, if a later one has taken its place.
    pub results: Vec<UnitFile>,
    #[serde(flatten)]
    pub took: Took,
    /// An `Update` of an empty screen, with all that the round has printed.
    pub printed: UnitFile,
}

/// The trainings that others have left here.
pub struct Errands {
    list: Mutex<BTreeMap<(NodeId, String), Entry>>,
    notebook: Notebook,
    /// Tells of each training that comes to its end here while its requester is away.
    pub ended: broadcast::Sender<Arc<Errand>>,
}

struct Entry {
    errand: Arc<Errand>,
    /// Goes on with it when the requester is away. It stops when this is dropped.
    task: JoinSet<()>,
}

/// A training that can go on without its requester.
pub struct Errand {
    pub requester: NodeId,
    /// What the requester calls it.
    pub name: String,
    /// The round that it began with here.
    unit: WorkUnit,
    instructions: Instructions,
    state: watch::Sender<State>,
    /// Held while the notebook changes.
    written: tokio::sync::Mutex<Written>,
}

/// How far a training has got here.
struct State {
    progress: Progress,
    run: Option<Arc<Run>>,
    /// The rounds that the requester may not have, as far as they are done.
    done: Vec<RoundDone>,
    /// Keeps their files in the store.
    _kept: Option<Reservation>,
    /// Keeps those that other jobs may take.
    _left_kept: Option<Reservation>,
}

/// What the notebook has to say about it, besides the rounds that are done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// The round that is running, or else the next one.
    pub round: u32,
    /// What it starts from. Missing if it is the one that came from the requester.
    state: Option<UnitFile>,
    search: Option<Search>,
    /// The first round that the requester may not have.
    pub first_unknown: u32,
    /// How many times in a row the round has gone wrong.
    failures: u32,
    /// Why it does not go on, or what went wrong last.
    problem: Option<String>,
    /// Without the requester, there is nothing more to do.
    is_over: bool,
    /// Since when the requester is away, if it is.
    alone_since: Option<DateTime<Utc>>,
    /// Of the trainings of the same requester, those with a lesser one come first.
    place: u32,
    /// What other jobs may take from this one, at the place that it has among the results.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    left: Vec<UnitFile>,
    /// What this job has taken from the others. Missing if it has not done so yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taken: Option<Arc<[UnitFile]>>,
}

/// What the notebook knows of a training.
#[derive(Default)]
enum Written {
    #[default]
    Nothing,
    /// These rounds, with so many results each. A state may leave them later.
    Rounds(BTreeMap<u32, usize>),
    /// It must not come back.
    Erased,
}

/// What there is for a requester that is back.
pub enum Found {
    /// All that is done is known, and this round is running.
    Running(u32, Arc<Run>),
    /// These rounds are done. If there are no more because something went wrong, this says
    /// what it was.
    Done { rounds: Vec<RoundDone>, problem: Option<String> },
}

/// Goes on with all trainings that were here when the node stopped. To be called once.
pub fn go_on(node: &Arc<Node>) {
    for entry in node.errands.list.lock().unwrap().values_mut() {
        let (node, errand) = (node.clone(), entry.errand.clone());
        entry.task.spawn(async move {
            if let Err(error) = errand.check_files(&node.store).await {
                warn!("cannot go on with the training {}: {error:#}", errand.name);
                node.errands.forget(&errand).await;
                return;
            }
            // Often both have been switched off, and the requester decides again.
            let is_back = node.network.wait_until_connected(errand.requester);
            let _ = timeout(node.network.time_to_arrive(), is_back).await;
            look_after(node, errand).await;
        });
    }
}

impl Instructions {
    /// For a job that a single machine does. Others may wait for this `best` state.
    pub fn of(job: &Job, best: Option<UnitFile>) -> Instructions {
        let state = job.manifest.state().map(str::to_owned);
        let divide = job.manifest.divide().to_vec();
        let (rounds, search) = (job.manifest.parts(), Search::of(job));
        Instructions { rounds, state, search, best, divide, awaited: Vec::new() }
    }

    /// Fails if they make no sense for this unit.
    fn check(&self, unit: &WorkUnit) -> Result<()> {
        let units = if self.state.is_some() { 1 } else { self.rounds };
        let is_possible = unit.round < self.rounds && unit.unit == 0 && unit.units == units;
        ensure!(is_possible && units <= MOST_UNITS, "it does not say how to go on");
        self.awaited.iter().try_for_each(AwaitedInput::check)
    }

    /// What its requester calls one of its parts.
    fn describe(&self, round: u32) -> String {
        let kind = if self.state.is_some() { "round" } else { "unit" };
        format!("{kind} {round}")
    }
}

impl Errands {
    /// Finds in the notebook what was here when the node stopped.
    pub fn open(notebook: &Path, store: &Store) -> Result<Errands> {
        let notebook = Notebook::open(notebook)?;
        let mut list = BTreeMap::new();
        for note in notebook.read()? {
            let place = (note.requester, note.unit.job.clone());
            if let Some(errand) = Errand::written_as(note, store) {
                list.insert(place, Entry { errand: Arc::new(errand), task: JoinSet::new() });
            }
        }
        Ok(Errands {
            list: Mutex::new(list),
            notebook,
            ended: broadcast::Sender::new(MOST_ERRANDS),
        })
    }

    /// Fails if a training cannot go on here without its requester, from this unit on.
    pub fn check(&self, node: &Node, requester: NodeId, unit: &WorkUnit) -> Result<Instructions> {
        let instructions = unit.errand.clone().context("it does not say how to go on")?;
        instructions.check(unit)?;
        ensure!(node.queue.lent().alone != Alone::Never, "its owner does not let it go on alone");
        let others = self.names_of(requester).into_iter().filter(|name| *name != unit.job);
        ensure!(others.count() < MOST_ERRANDS, "it keeps {MOST_ERRANDS} of our jobs already");
        Ok(instructions)
    }

    /// A round of someone else has started here, or has to wait for its turn, if there is no
    /// `run`. If it came with instructions, and our owner agrees, the training goes on from
    /// now on even without its requester.
    pub async fn begin(
        &self,
        node: &Arc<Node>,
        requester: NodeId,
        unit: &WorkUnit,
        run: Option<&Arc<Run>>,
    ) -> Option<Arc<Errand>> {
        let places = self.of(requester).into_iter().map(|errand| errand.place());
        let mut place = places.max().map_or(0, |last| last + 1);
        // If it was here already, the requester has decided how it goes on from now on.
        if let Some(earlier) = self.find(requester, &unit.job) {
            place = earlier.place();
            self.forget(&earlier).await;
        }
        let instructions = self.check(node, requester, unit).ok()?;
        let state = State::new(&instructions, unit.round, place, run.cloned());
        let errand = Arc::new(Errand::new(requester, unit.clone(), instructions, state));
        let mut task = JoinSet::new();
        task.spawn(look_after(node.clone(), errand.clone()));
        let place = (requester, unit.job.clone());
        self.list.lock().unwrap().insert(place, Entry { errand: errand.clone(), task });
        Some(errand)
    }

    /// A training has come before its turn, with all its files. Fails if it cannot stay.
    pub async fn wait_for_turn(
        &self,
        node: &Arc<Node>,
        requester: NodeId,
        unit: &WorkUnit,
    ) -> Result<()> {
        // Its turn may have come while the files were travelling.
        let is_further = |errand: Arc<Errand>| {
            let progress = &errand.state.borrow().progress;
            progress.round >= unit.round && !progress.is_over
        };
        if !self.find(requester, &unit.job).is_some_and(is_further) {
            self.check(node, requester, unit)?;
            self.begin(node, requester, unit, None).await;
        }
        Ok(())
    }

    /// Whether this training may ask for its next turn, although others of its requester come
    /// first. Those that can go on must be running already, and leave room for this one.
    fn may_ask_for_a_turn(&self, errand: &Errand, node: &Node) -> bool {
        // Then it is about to stop, but it may notice only a moment later.
        if node.queue.lent().alone == Alone::Never {
            return false;
        }
        let mut earlier = self.of(errand.requester);
        earlier.retain(|other| other.place() < errand.place());
        // This comes before the others are asked. If one of them ended in between, its room
        // is for its own next round, and it says so.
        let needs = &errand.unit.needs;
        // If this machine is not lent, the others cannot go on either. Then they do not say
        // that they want to, but they still come first when it is lent again.
        let Ok(machine) = worker::machine_for(node, errand.requester, needs) else {
            return false;
        };
        let has_room = node.queue.has_room_now(&needs.limits, machine.device);
        if earlier.iter().any(|other| other.wants_a_turn(node)) {
            return false;
        }
        !earlier.iter().any(|other| other.is_running()) || has_room
    }

    /// The files that the next rounds of all trainings need.
    pub fn files_to_come(&self) -> Vec<UnitFile> {
        let files = |errand: Arc<Errand>| errand.next_unit().files.to_vec();
        self.all().into_iter().flat_map(files).collect()
    }

    pub fn find(&self, requester: NodeId, job: &str) -> Option<Arc<Errand>> {
        let list = self.list.lock().unwrap();
        list.get(&(requester, job.to_owned())).map(|entry| entry.errand.clone())
    }

    /// What a requester calls the trainings that it has left here, in the order that it wants.
    pub fn names_of(&self, requester: NodeId) -> Vec<String> {
        self.of(requester).iter().map(|errand| errand.name.clone()).collect()
    }

    fn of(&self, requester: NodeId) -> Vec<Arc<Errand>> {
        let mut theirs = self.all();
        theirs.retain(|errand| errand.requester == requester);
        theirs.sort_by_key(|errand| errand.place());
        theirs
    }

    fn all(&self) -> Vec<Arc<Errand>> {
        self.list.lock().unwrap().values().map(|entry| entry.errand.clone()).collect()
    }

    /// Nobody wants this any more. If it is running, it stops.
    pub async fn forget(&self, errand: &Arc<Errand>) {
        // This comes first, because whoever calls this may stop with the training.
        errand.erase(&self.notebook).await;
        self.list.lock().unwrap().retain(|_, entry| !Arc::ptr_eq(&entry.errand, errand));
    }

    /// Whoever our owner no longer trusts has nothing to do here any more.
    pub async fn keep_only_those_of(&self, trusted: &[TrustedNode]) {
        for errand in self.all() {
            if !trusted.iter().any(|other| other.id == errand.requester) {
                self.forget(&errand).await;
            }
        }
    }

    /// The node is closing. All that is here goes on when it starts again.
    pub async fn close(&self, store: &Arc<Store>) {
        for errand in self.all() {
            errand.write_down(&self.notebook, store).await;
        }
        self.list.lock().unwrap().clear();
    }
}

/// Goes on with a training whenever its requester is out of reach.
async fn look_after(node: Arc<Node>, errand: Arc<Errand>) {
    let was_over = errand.is_over();
    let work = async {
        tokio::select! {
            // If all is done, it does not matter how long this has taken.
            biased;
            () = errand.do_rounds(&node) => {}
            alone = errand.wait_until_too_long_alone(&node) => errand.stop(match alone {
                Alone::Never => "its owner does not let it go on alone".into(),
                Alone::For(time) => format!("its owner lets it go on alone for {time} at most"),
            }),
        }
        if errand.is_alone() {
            errand.write_down(&node.errands.notebook, &node.store).await;
            if !was_over {
                // This only fails if nobody wants to know.
                let _ = node.errands.ended.send(errand.clone());
            }
        }
        // The results stay here.
        pending().await
    };
    tokio::select! {
        () = work => {}
        () = errand.watch_the_requester(&node) => {}
        () = errand.keep_its_files(&node.store) => {}
        () = errand.wait_until_too_old() => {
            info!("nobody has collected the training {} for a month", errand.name);
            node.errands.forget(&errand).await;
        }
    }
}

impl Errand {
    fn new(requester: NodeId, unit: WorkUnit, instructions: Instructions, state: State) -> Errand {
        let (name, state) = (unit.job.clone(), watch::Sender::new(state));
        Errand { requester, name, unit, instructions, state, written: Default::default() }
    }

    /// The training as the notebook describes it. Missing if it makes no sense.
    fn written_as(note: Note, store: &Store) -> Option<Errand> {
        let Note { requester, unit, mut progress, done } = note;
        let instructions = unit.errand.clone()?;
        // If the requester was still there when the node stopped, it has left us now.
        progress.alone_since.get_or_insert_with(Utc::now);
        let written = done.iter().map(|done| (done.round, done.results.len())).collect();
        let kept = store.reserve(&files_of(&done));
        let _kept = kept.inspect_err(|error| warn!("cannot keep {}: {error:#}", unit.job)).ok();
        let _left_kept = store.reserve(&progress.left).ok();
        let state = State { progress, run: None, done, _kept, _left_kept };
        let written = Written::Rounds(written).into();
        Some(Errand { written, ..Errand::new(requester, unit, instructions, state) })
    }

    /// Fails if what is done has not outlived a crash.
    async fn check_files(&self, store: &Arc<Store>) -> Result<()> {
        let files = files_of(&self.state.borrow().done);
        let missing = store.find_missing(&files).await?;
        ensure!(missing.is_empty(), "the disk has lost {} of its files", missing.len());
        Ok(())
    }

    /// Does one round after the other, as long as the requester is away.
    async fn do_rounds(&self, node: &Arc<Node>) {
        loop {
            let run = self.state.borrow().run.clone();
            if let Some(run) = run {
                let end = run.wait_for_the_end().await;
                self.take_note(&run, end, &node.store);
                if self.is_alone() {
                    self.write_down(&node.errands.notebook, &node.store).await;
                }
            }
            if self.is_over() {
                return;
            }
            node.network.wait_until_lost(self.requester).await;
            if !self.take_from_others(node).await || !node.errands.may_ask_for_a_turn(self, node) {
                sleep(TIME_TO_LET_OTHERS_GO).await;
            } else if let Err(reason) = self.do_next_round(node).await {
                debug!("cannot go on with the training {}: {reason:#}", self.name);
                sleep(TIME_TO_TRY_AGAIN).await;
            }
        }
    }

    /// Takes the inputs that other jobs make here, if it has not done so yet. Returns false
    /// if they are not ready.
    async fn take_from_others(&self, node: &Node) -> bool {
        if self.has_all_inputs() {
            return true;
        }
        if !self.can_take_from_others(node) {
            return false;
        }
        let mut taken = Vec::new();
        for awaited in &self.instructions.awaited {
            let other = node.errands.find(self.requester, &awaited.made_by);
            let files = other.map(|other| awaited.find_in(&other.state.borrow().progress.left));
            match files {
                Some(files) if !files.is_empty() => taken.extend(files),
                _ => {
                    let (input, wanted) = (&awaited.input, &awaited.wanted);
                    self.stop(format!("in/{input} is missing: nobody has left {wanted}"));
                    return false;
                }
            }
        }
        // The other job may be forgotten before this one is done.
        let hashes = taken.iter().map(|file| file.hash).collect();
        if let Err(error) = node.store.put_on_disk(hashes).await {
            debug!("cannot keep the inputs of {}: {error:#}", self.name);
            return false;
        }
        self.state.send_modify(|state| state.progress.taken = Some(taken.into()));
        if let Err(error) = self.files_for_round(0) {
            self.stop(format!("{error:#}"));
        }
        self.write_down(&node.errands.notebook, &node.store).await;
        !self.is_over()
    }

    fn has_all_inputs(&self) -> bool {
        self.instructions.awaited.is_empty() || self.state.borrow().progress.taken.is_some()
    }

    /// Whether all the jobs that make its inputs are done, and have gone well.
    fn can_take_from_others(&self, node: &Node) -> bool {
        self.instructions.awaited.iter().all(|awaited| {
            let other = node.errands.find(self.requester, &awaited.made_by);
            other.is_some_and(|other| other.has_gone_well())
        })
    }

    fn has_gone_well(&self) -> bool {
        let progress = &self.state.borrow().progress;
        progress.is_over && progress.problem.is_none()
    }

    /// What the job began with: its files, and those that it has taken from others.
    fn first_files(&self) -> Vec<UnitFile> {
        let taken = self.state.borrow().progress.taken.clone();
        [&*self.unit.files, taken.as_deref().unwrap_or_default()].concat()
    }

    /// Fails if the job has gone on here with other files than these. Then its requester has
    /// no use for what it has done.
    pub fn check_first_files(&self, fingerprint: FileHash) -> Result<()> {
        ensure!(
            !self.has_all_inputs() || awaited::fingerprint(&self.first_files()) == fingerprint,
            "its scripts or inputs are no longer those that it began with"
        );
        Ok(())
    }

    /// Starts the next round, unless the requester is back before this machine has time.
    /// Fails if it is not possible now.
    async fn do_next_round(&self, node: &Arc<Node>) -> Result<()> {
        let unit = self.next_unit();
        let files = node.store.reserve(&unit.files)?;
        if !node.store.find_missing(&unit.files).await?.is_empty() {
            self.stop("its files had to make room for others".into());
            return Ok(());
        }
        let turn = tokio::select! {
            turn = worker::give_turn(node, self.requester, &unit.needs) => turn?,
            () = node.network.wait_until_connected(self.requester) => return Ok(()),
        };
        let name = node.name_of(self.requester);
        let what = self.instructions.describe(self.rounds_done());
        info!("{name} is away: doing {what} of {} without it", self.name);
        let run = Run::start(node, self.requester, &unit, turn, files);
        self.state.send_modify(|state| state.run = Some(run));
        Ok(())
    }

    fn place(&self) -> u32 {
        self.state.borrow().progress.place
    }

    /// The requester wants so many others before this one.
    pub fn comes_after(&self, others: u32) {
        self.state.send_modify(|state| state.progress.place = others);
    }

    fn is_over(&self) -> bool {
        self.state.borrow().progress.is_over
    }

    /// Its best round, if it looks for that, and why it does not go on, if something has
    /// gone wrong.
    pub fn how_it_ended(&self) -> (Option<BestRound>, Option<String>) {
        let progress = &self.state.borrow().progress;
        let best = progress.search.as_ref().and_then(Search::best).cloned();
        (best, progress.problem.clone())
    }

    fn is_running(&self) -> bool {
        self.state.borrow().run.as_ref().is_some_and(|run| run.has_its_turn())
    }

    /// Whether it is waiting for its next turn, or about to. If this machine cannot do the
    /// round at the moment, others need not wait for it.
    fn wants_a_turn(&self, node: &Node) -> bool {
        let is_possible = || worker::machine_for(node, self.requester, &self.unit.needs).is_ok();
        let has_inputs = || self.has_all_inputs() || self.can_take_from_others(node);
        !self.is_over() && !self.is_running() && has_inputs() && is_possible()
    }

    /// The round that comes next.
    fn next_unit(&self) -> WorkUnit {
        let next = self.rounds_done();
        // Without all its inputs, nobody can divide them yet.
        let files = self.files_for_round(next).unwrap_or_else(|_| self.first_files());
        let needs = Needs { files: units::room_for(&files), ..self.unit.needs.clone() };
        let (round, unit) = if self.instructions.state.is_some() { (next, 0) } else { (0, next) };
        WorkUnit { round, unit, needs, files: files.into(), errand: None, ..self.unit.clone() }
    }

    fn files_for_round(&self, round: u32) -> Result<Vec<UnitFile>> {
        let Instructions { rounds, state, divide, .. } = &self.instructions;
        let files = self.first_files();
        let Some(name) = state else { return files_for(round, *rounds, divide, files) };
        Ok(match &self.state.borrow().progress.state {
            Some(start) => units::with_state(&files, name, start),
            None => files,
        })
    }

    /// Takes note of how a round has ended.
    fn take_note(&self, run: &Run, end: End, store: &Store) {
        self.state.send_modify(|state| {
            state.run = None;
            let result = match end {
                // It is not its fault, so it is done again.
                End::TakenBack => return,
                End::Over(Outcome::Failed { reason, .. }) | End::Broken(reason) => {
                    Err(anyhow!(reason))
                }
                End::Over(Outcome::Finished { results, took }) => {
                    state.add(&self.instructions, run, results, took, store)
                }
            };
            let progress = &mut state.progress;
            if let Err(error) = result {
                let what = self.instructions.describe(progress.round);
                progress.problem = Some(format!("{what} went wrong: {error:#}"));
                progress.failures += 1;
                progress.is_over = progress.failures >= MOST_FAILURES;
            }
        });
    }

    /// Does nothing more for this reason. If a round is running, it stops.
    fn stop(&self, problem: String) {
        self.state.send_modify(|state| {
            state.run = None;
            state.progress.problem = Some(problem);
            state.progress.is_over = true;
        });
    }

    /// Whether the requester is away.
    fn is_alone(&self) -> bool {
        self.state.borrow().progress.alone_since.is_some()
    }

    /// Takes note of when the requester leaves and comes back.
    async fn watch_the_requester(&self, node: &Arc<Node>) {
        loop {
            node.network.wait_until_lost(self.requester).await;
            self.state.send_modify(|state| {
                state.progress.alone_since.get_or_insert_with(Utc::now);
            });
            self.write_down(&node.errands.notebook, &node.store).await;
            node.network.wait_until_connected(self.requester).await;
            self.state.send_modify(|state| state.progress.alone_since = None);
            self.write_down(&node.errands.notebook, &node.store).await;
        }
    }

    /// It may wait for days before it needs its files. In the meantime others that nobody
    /// needs should make room first.
    async fn keep_its_files(&self, store: &Store) {
        loop {
            sleep(TIME_BETWEEN_USES).await;
            if !self.is_over() {
                // If there is no room at the moment, those that are running come first.
                let _ = store.reserve(&self.next_unit().files);
            }
        }
    }

    /// Waits until this has gone on alone for longer than our owner wants. Returns how long
    /// they want.
    async fn wait_until_too_long_alone(&self, node: &Node) -> Alone {
        let mut state = self.state.subscribe();
        loop {
            let since = state.borrow_and_update().progress.alone_since;
            tokio::select! {
                alone = async { node.queue.wait_until_too_long_alone(since.unwrap()).await },
                    if since.is_some() => return alone,
                _ = state.changed() => {}
            }
        }
    }

    /// Waits until the requester has been away for so long that it will not come back.
    async fn wait_until_too_old(&self) {
        loop {
            let since = self.state.borrow().progress.alone_since;
            if since.is_some_and(|since| time_since(since) >= LONGEST_STAY) {
                return;
            }
            sleep(TIME_BETWEEN_LOOKS).await;
        }
    }

    /// Writes in the notebook how far this has got, once all the files are on the disk.
    async fn write_down(&self, notebook: &Notebook, store: &Arc<Store>) {
        let mut written = self.written.lock().await;
        let known = match &*written {
            Written::Nothing => None,
            Written::Rounds(known) => Some(known),
            Written::Erased => return,
        };
        let (progress, done) = {
            let state = self.state.borrow();
            (state.progress.clone(), state.done.clone())
        };
        let is_known = |done: &&RoundDone| {
            known.and_then(|known| known.get(&done.round)) == Some(&done.results.len())
        };
        let changed: Vec<_> = done.iter().filter(|done| !is_known(done)).cloned().collect();
        let mut files: Vec<FileHash> = files_of(&changed).iter().map(|file| file.hash).collect();
        if known.is_none() {
            files.extend(self.next_unit().files.iter().map(|file| file.hash));
        }
        let write = async {
            store.put_on_disk(files).await?;
            notebook.write(self.requester, &self.unit, &progress, &changed)
        };
        match write.await {
            Ok(()) => {
                let rounds = done.iter().map(|done| (done.round, done.results.len()));
                *written = Written::Rounds(rounds.collect());
            }
            // It goes on all the same, as long as this machine does not stop.
            Err(error) => warn!("cannot write down the training {}: {error:#}", self.name),
        }
    }

    async fn erase(&self, notebook: &Notebook) {
        let mut written = self.written.lock().await;
        if let Written::Rounds(_) = mem::replace(&mut *written, Written::Erased)
            && let Err(error) = notebook.erase(self.requester, &self.name)
        {
            warn!("cannot erase the training {}: {error:#}", self.name);
        }
    }

    /// The requester has all the rounds before this one.
    pub async fn is_known_until(&self, round: u32, node: &Node) {
        self.state.send_modify(|state| {
            let first_unknown = &mut state.progress.first_unknown;
            *first_unknown = round.max(*first_unknown);
            state.leave_out_what_is_known();
        });
        let is_written = matches!(&*self.written.lock().await, Written::Rounds(_));
        if is_written {
            self.write_down(&node.errands.notebook, &node.store).await;
        }
    }

    /// How many rounds are done, with those before it came here.
    pub fn rounds_done(&self) -> u32 {
        self.state.borrow().progress.round
    }

    /// What there is from this round on. Fails if some of it is no longer here, or if the
    /// training has not got that far.
    pub fn since(&self, round: u32) -> Result<Found> {
        let state = self.state.borrow();
        let known = state.progress.first_unknown..=state.progress.round;
        ensure!(known.contains(&round), "it cannot go on from round {round}");
        let rounds = state.done.iter().filter(|done| done.round >= round);
        let rounds: Vec<RoundDone> = rounds.cloned().collect();
        Ok(match &state.run {
            Some(run) if rounds.is_empty() => Found::Running(state.progress.round, run.clone()),
            _ => Found::Done { rounds, problem: state.progress.problem.clone() },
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
    fn new(instructions: &Instructions, round: u32, place: u32, run: Option<Arc<Run>>) -> State {
        let progress = Progress {
            round,
            state: None,
            search: instructions.search.clone(),
            first_unknown: round,
            failures: 0,
            problem: None,
            is_over: false,
            alone_since: None,
            place,
            left: awaited::placed_in(BEST, &instructions.best).collect(),
            taken: None,
        };
        State { progress, run, done: Vec::new(), _kept: None, _left_kept: None }
    }

    /// One more round is done. Keeps what it has left, and gets the next one ready.
    fn add(
        &mut self,
        instructions: &Instructions,
        run: &Run,
        results: Vec<UnitFile>,
        took: Took,
        store: &Store,
    ) -> Result<()> {
        let round = self.progress.round;
        let find = |name: &str| results.iter().find(|file| file.path == name);
        let find_state = |name: &String| {
            find(name).cloned().with_context(|| format!("it did not write its state, {name}"))
        };
        let state = instructions.state.as_ref().map(find_state).transpose()?;
        let metrics = find(metrics::FILE).map(|file| store.path(file.hash));
        let mut search = self.progress.search.clone();
        let outlook = search
            .as_mut()
            .map_or(Outlook::GoesOn, |search| search.outlook_after(round, metrics.as_deref()));
        let goes_on = outlook == Outlook::GoesOn;

        let mut done = self.done.clone();
        let best = search.as_ref().and_then(Search::best).map(|best| best.round);
        for earlier in &mut done {
            // If this round has gone wrong, the one before it was the last good one.
            let is_last_good = !goes_on && earlier.round + 1 == round;
            if best != Some(earlier.round) && !is_last_good {
                earlier.results.retain(|file| Some(&file.path) != instructions.state.as_ref());
            }
        }
        let (printed, _) = run.screen.after(0);
        let (hash, size) = store.add(serde_json::to_vec(&printed)?.as_slice())?;
        let printed = UnitFile { path: PRINTED.into(), hash, size };
        let machine = run.machine.clone();
        let left = self.left_after(round, state.as_ref(), best == Some(round), &results);
        done.push(RoundDone { round, machine, results, took, printed });

        let kept = store.reserve(&files_of(&done))?;
        self._left_kept = Some(store.reserve(&left)?);
        (self.done, self._kept) = (done, Some(kept));
        let too_many = files_of(&self.done).len() > MOST_FILES;
        let problem = if outlook == Outlook::HasGoneWrong {
            Some(format!("it has gone wrong in {}", instructions.describe(round)))
        } else {
            too_many.then(|| "its results are too many files to keep more of them".into())
        };
        self.progress = Progress {
            round: round + 1,
            state,
            search,
            failures: 0,
            problem,
            left,
            is_over: !goes_on || round + 1 >= instructions.rounds || too_many,
            ..self.progress.clone()
        };
        self.leave_out_what_is_known();
        Ok(())
    }

    /// What other jobs may take from this one after a round, which has left these results.
    fn left_after(
        &self,
        round: u32,
        state: Option<&UnitFile>,
        is_best: bool,
        results: &[UnitFile],
    ) -> Vec<UnitFile> {
        let mut left = self.progress.left.clone();
        let Some(state) = state else {
            left.extend(awaited::placed_in(&saving::folder_of_unit(round), results));
            return left;
        };
        for folder in [Some(LAST), is_best.then_some(BEST)].into_iter().flatten() {
            left.retain(|file| !file.path.starts_with(&format!("{folder}/")));
            left.extend(awaited::placed_in(folder, [state]));
        }
        left
    }

    fn leave_out_what_is_known(&mut self) {
        self.done.retain(|done| done.round >= self.progress.first_unknown);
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
