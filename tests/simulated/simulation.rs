//! Builds machines that pretend to compute, and jobs for them to run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::ready;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use mulo::backup;
use mulo::commands::{self, Request, Submission};
use mulo::control;
use mulo::dispatcher::Dispatcher;
use mulo::errands::{self, Errands};
use mulo::job::{Limits, Needs, UnitFile, Work, WorkUnit};
use mulo::jobs::{self, Jobs, Options};
use mulo::ledger::History;
use mulo::load::{AskGpu, Gauges};
use mulo::machine::{self, Device, Gpu};
use mulo::net::protocol::{Conversation, Message};
use mulo::net::{self, Network, NetworkOptions};
use mulo::node::{self, Node};
use mulo::offers::Offer;
use mulo::own_command;
use mulo::page::{
    self,
    access::{Access, OwnerOnly},
};
use mulo::progress::{End, UnitState};
use mulo::quantity::{Alone, Hours, Size, TimeSpan};
use mulo::queue::Queue;
use mulo::requester::{self, Answer};
use mulo::runner::MachineInfo;
use mulo::runner::fake::{Behaviour, FakeRunner, STATE, distance_from_target, read_weights};
use mulo::settings::Settings;
use mulo::store::Store;
use tempfile::TempDir;
use tokio::runtime::{self, Runtime};
use tokio::sync::{broadcast, watch};

/// Far longer than any job in these tests takes.
const LONGEST_JOB: Duration = Duration::from_secs(60);
/// How many threads each machine has.
const THREADS: usize = 2;
/// After this time nobody waits any more for a machine that has lost its power.
const TIME_TO_BE_FORGOTTEN: Duration = Duration::from_secs(20);

#[derive(Clone, Copy)]
pub struct Machine {
    pub name: &'static str,
    /// Machines of the same kind round numbers in the same way.
    pub kind: &'static str,
    pub python: &'static str,
    pub cpus: u32,
    /// Steps of the fake training that it does in a second.
    pub speed: f64,
    pub behaviour: Behaviour,
    /// Whoever says nothing for this long is considered gone. The usual time is
    /// the real one, because the computer that runs the tests may be slow.
    pub longest_silence: Duration,
    /// The address of its network card, if it has a cable.
    pub card: Option<&'static str>,
    /// Who hears what it says to wake others. The real network never does.
    pub listens: SocketAddr,
    /// What its GPU says when it is asked how busy it is, if it has one. No job
    /// uses it.
    pub ask_gpu: Option<AskGpu>,
    /// How much memory its GPU has. Without it, it lends none.
    pub gpu_memory: Option<Size>,
}

/// A machine that is not running now, but still has its disk.
pub struct SleepingMachine {
    machine: Machine,
    folder: Arc<TempDir>,
}

pub struct SimulatedNode {
    pub node: Arc<Node>,
    runner: Arc<FakeRunner>,
    machine: Machine,
    /// Every machine has a runtime of its own. Without it nothing in the node
    /// moves any more, as when a real machine loses power.
    runtime: Option<Runtime>,
    handle: runtime::Handle,
    folder: Arc<TempDir>,
}

/// What a job is about, in the words of the manifest.
#[derive(Clone, Copy)]
pub struct Job<'a> {
    pub run: &'a str,
    pub work: &'a str,
    pub limits: &'a str,
    pub verify: &'a str,
}

pub struct FinishedJob {
    pub results: PathBuf,
    /// What the owner has seen on the screen.
    pub lines: Vec<String>,
}

impl Machine {
    pub fn named(name: &'static str) -> Machine {
        Machine {
            name,
            kind: "laptop",
            python: "python-3",
            cpus: 4,
            speed: 2000.0,
            behaviour: Behaviour::Honest,
            longest_silence: NetworkOptions::default().longest_silence,
            card: None,
            listens: ([127, 0, 0, 1], 9).into(),
            ask_gpu: None,
            gpu_memory: None,
        }
    }

    /// A machine twenty times faster than the others. It is of another kind, so nobody
    /// repeats what it does.
    pub fn fast(name: &'static str) -> Machine {
        Machine { speed: 40_000.0, kind: "fast", ..Machine::named(name) }
    }

    /// A machine that is going to lose its power. The others notice it within a
    /// second, so that its test does not take long.
    pub fn doomed(name: &'static str) -> Machine {
        Machine { longest_silence: Duration::from_secs(1), ..Machine::named(name) }
    }

    pub async fn start(self) -> SimulatedNode {
        self.start_in(tempfile::tempdir().unwrap().into()).await
    }

    /// Starts a new machine with the node of another one, from its backup.
    pub async fn start_from(self, backup: &Path) -> SimulatedNode {
        let folder = tempfile::tempdir().unwrap();
        backup::restore(backup, folder.path()).unwrap();
        self.start_in(folder.into()).await
    }

    /// Starts a machine that finds in this folder what it had left there.
    async fn start_in(self, folder: Arc<TempDir>) -> SimulatedNode {
        let runtime = runtime::Builder::new_multi_thread()
            .worker_threads(THREADS)
            .enable_all()
            .build()
            .unwrap();
        let build = self.build_node(folder.path().to_owned());
        let (node, runner) = runtime.spawn(build).await.unwrap();
        runtime.spawn(net::run(node.clone()));
        let (machine, handle) = (self, runtime.handle().clone());
        let runtime = Some(runtime);
        let node = SimulatedNode { node, runner, machine, runtime, handle, folder };
        node.go_on_with_old_jobs();
        node
    }

    /// Starts a machine that shares the clock of the test, where minutes can
    /// pass at once. It has no contact with others.
    pub async fn start_alone(self) -> SimulatedNode {
        let folder = Arc::new(tempfile::tempdir().unwrap());
        let (node, runner) = self.build_node(folder.path().to_owned()).await;
        let handle = runtime::Handle::current();
        SimulatedNode { node, runner, machine: self, runtime: None, handle, folder }
    }

    async fn build_node(self, folder: PathBuf) -> (Arc<Node>, Arc<FakeRunner>) {
        let settings = Settings {
            name: self.name.into(),
            cpus: self.cpus,
            memory: Size::gigabytes(16),
            gpu: self.gpu_memory.is_some(),
            hours: Hours::Always,
            stop_at: None,
            on_battery: false,
            wake: false,
            longest_unit: TimeSpan::minutes(60),
            alone: Alone::For(TimeSpan::minutes(60)),
            cache: Size::gigabytes(1),
            libraries: BTreeSet::new(),
            hidden: BTreeSet::new(),
            notify: None,
            images: BTreeMap::new(),
        };
        // After a crash, its owner's choices are still there.
        if !folder.join("settings.toml").exists() {
            settings.save(&folder).unwrap();
        }
        let settings = Settings::load(&folder).unwrap();
        let machine = machine::Machine {
            processor: self.kind.into(),
            cpus: self.cpus,
            memory: settings.memory,
            gpu: match self.ask_gpu {
                Some(_) => {
                    Ok(Gpu { name: "a GPU".into(), driver: "1".into(), memory: self.gpu_memory })
                }
                None => Err(anyhow!("this machine has none")),
            },
            has_battery: self.kind.contains("laptop"),
        };
        let store = Arc::new(Store::open(folder.join("files"), settings.cache).unwrap());
        let runner = Arc::new(FakeRunner {
            store: store.clone(),
            behaviour: self.behaviour,
            kind: self.kind.into(),
            python: self.python.into(),
            speed: self.speed,
            begun: AtomicU32::new(0),
        });
        let (key, ledger) = node::open_identity(&folder).unwrap();
        let (id, access, ledger) = (key.public(), Access::new(&key), Arc::new(ledger));
        let name = watch::Sender::new(settings.name.clone());
        let cards = folder.join("cards");
        if let Some(address) = self.card {
            describe_card(&cards.join("eth0"), address);
        }
        let (listens, longest_silence) = (Some(self.listens), self.longest_silence);
        let options = NetworkOptions { port: 0, discover: false, longest_silence, cards, listens };
        let jobs = Jobs::open(&folder.join("jobs.sqlite")).unwrap();
        let errands = Errands::open(&folder.join("errands.sqlite"), &store).unwrap();
        let node = Node {
            id,
            gauges: Gauges::new(self.ask_gpu),
            network: Network::start(key, name.subscribe(), &options).await.unwrap(),
            name,
            lock: node::lock(&folder).unwrap(),
            changing_settings: Mutex::default(),
            folder,
            machine,
            store,
            ledger: ledger.clone(),
            queue: Queue::new(id, ledger, settings, self.gpu_memory),
            runner: runner.clone(),
            jobs,
            dispatcher: Dispatcher::default(),
            errands,
            access,
        };
        (Arc::new(node), runner)
    }
}

impl SimulatedNode {
    /// Sends a job from this node and waits for its results.
    pub async fn submit(&self, job: Job<'_>) -> Result<FinishedJob, String> {
        let number = self.start_job(job).number;
        self.wait_for(number).await
    }

    /// Waits for the results of a job that is running.
    pub async fn wait_for(&self, job: u32) -> Result<FinishedJob, String> {
        let job = self.node.jobs.find(job).unwrap();
        match end_of(&job).await {
            End::Done => {}
            End::Failed(reason) => return Err(reason),
            end => panic!("nobody should have stopped this job: {end:?}"),
        }
        let lines = job.progress.report().lines.iter().cloned().collect();
        Ok(FinishedJob { results: job.results.clone(), lines })
    }

    fn go_on_with_old_jobs(&self) {
        let _runtime = self.handle.enter();
        jobs::go_on(&self.node);
        errands::go_on(&self.node);
    }

    /// Sends a job from this node, without waiting for it.
    pub fn start_job(&self, job: Job<'_>) -> Arc<jobs::Job> {
        self.start_from(&self.write_manifest(job)).unwrap()
    }

    /// The same, from a manifest that is already there.
    pub fn start_from(&self, manifest: &Path) -> anyhow::Result<Arc<jobs::Job>> {
        let _runtime = self.handle.enter();
        jobs::start(&self.node, manifest, None, &Options::default())
    }

    /// Sends a job that only these machines may work on, without waiting for it.
    pub async fn start_job_on(&self, machines: &[&str], job: Job<'_>) -> Arc<jobs::Job> {
        self.start_from_on(machines, &self.write_manifest(job)).await
    }

    /// The same, from a manifest that is already there.
    pub async fn start_from_on(&self, machines: &[&str], manifest: &Path) -> Arc<jobs::Job> {
        let (manifests, on) = (vec![manifest.to_owned()], names(machines));
        let submission = Submission { manifests, on, ..Submission::default() };
        self.command(Request::Submit(submission)).await.unwrap();
        self.node.jobs.list().pop().unwrap()
    }

    /// Goes on with a job that has ended, and waits for its results.
    pub async fn resume(&self, job: u32) -> Result<FinishedJob, String> {
        self.start_again(job).map_err(|error| format!("{error:#}"))?;
        self.wait_for(job).await
    }

    /// The same, without waiting for them.
    pub fn start_again(&self, job: u32) -> anyhow::Result<Arc<jobs::Job>> {
        let _runtime = self.handle.enter();
        jobs::resume(&self.node, job, None, None)
    }

    /// Goes on with a job that has ended, but from now on only these machines
    /// may work on it.
    pub async fn resume_on(&self, machines: &[&str], job: u32) -> Result<FinishedJob, String> {
        self.command(Request::Resume {
            job,
            on: Some(names(machines)),
            units: None,
            follow: false,
        })
        .await?;
        self.wait_for(job).await
    }

    /// Gives a command to this node, as its owner would. Returns what the
    /// terminal shows.
    pub async fn command(&self, request: Request) -> Result<String, String> {
        let node = self.node.clone();
        let answer = self.handle.spawn(async move { commands::answer(&node, request).await });
        let lines = answer.await.unwrap().map_err(|error| format!("{error:#}"))?;
        Ok(lines.join("\n"))
    }

    pub fn write_manifest(&self, job: Job<'_>) -> PathBuf {
        let folder = tempfile::tempdir_in(self.folder.path()).unwrap().keep();
        fs::create_dir(folder.join("code")).unwrap();
        fs::write(folder.join("code/script"), "the fake runner ignores this").unwrap();
        let Job { run, work, limits, verify } = job;
        let manifest = format!(
            "[job]\nname = \"job\"\nimage = \"fake\"\ncode = \"code\"\nrun = {run}\n\
             [work]\n{work}\n[limits]\n{limits}\n[verify]\n{verify}\n"
        );
        fs::write(folder.join("job.toml"), manifest).unwrap();
        folder.join("job.toml")
    }

    /// Runs a unit here for a stranger who has announced these needs. Returns
    /// what went wrong, if anything did.
    pub async fn run_for_a_stranger(
        &self,
        announced: &Needs,
        unit: &WorkUnit,
    ) -> Result<(), String> {
        let stranger = iroh::SecretKey::generate().public();
        let (ours, theirs) = Conversation::within_this_node();
        let send = async {
            let turn = requester::ask_for_turn(self.node.id, ours, announced).await;
            let Ok(Answer::Yes(mut turn)) = turn else { panic!("it was refused a turn") };
            turn.run(unit, &self.node.store, |_| {}).await
        };
        let (_, result) = tokio::join!(net::answer(&self.node, stranger, theirs), send);
        result.map(|_| ()).map_err(|failure| format!("{failure:?}"))
    }

    /// Answers the commands that arrive at the node's folder, from now on.
    pub fn listen(&self) {
        let (node, folder) = (self.node.clone(), self.node.folder.clone());
        self.handle.spawn(async move { control::serve(node, control::listen(&folder)?).await });
    }

    /// Runs the command of its owner whenever a job ends, from now on.
    pub fn tell_when_jobs_end(&self) {
        let node = self.node.clone();
        let (jobs, errands) = (node.jobs.ended.subscribe(), node.errands.ended.subscribe());
        self.handle.spawn(async move { own_command::watch(&node, jobs, errands).await });
    }

    /// Lets browsers use this node, from now on.
    pub async fn serve_the_page(&self) {
        let browsers = OwnerOnly::listen(self.node.network.port()).await.unwrap();
        self.handle.spawn(page::serve(self.node.clone(), browsers));
    }

    /// Decides to trust another node, as its owner would.
    pub fn trust(&self, other: &SimulatedNode) {
        let address = Some(([127, 0, 0, 1], other.node.network.port()).into());
        self.node.ledger.trust(other.node.id, &other.node.name(), address).unwrap();
        self.node.network.trust_has_changed();
    }

    pub fn distrust(&self, other: &SimulatedNode) {
        self.node.ledger.distrust(other.node.id).unwrap();
        self.node.network.trust_has_changed();
    }

    /// What this node knows about another one.
    pub fn history_with(&self, other: &SimulatedNode) -> History {
        self.node.ledger.history(other.node.id).unwrap()
    }

    /// How many results of another node were confirmed since the last wrong
    /// one, and how many were wrong.
    pub fn opinion_of(&self, other: &SimulatedNode) -> (u32, u32) {
        let History { confirmed, wrong, .. } = self.history_with(other);
        (confirmed, wrong)
    }

    /// What this node calls another one.
    pub fn calls(&self, other: &SimulatedNode) -> String {
        self.node.name_of(other.node.id)
    }

    /// How many units it has begun since it was switched on, for whoever.
    pub fn units_begun(&self) -> u32 {
        self.runner.begun.load(Ordering::Relaxed)
    }

    pub fn is_connected_to(&self, other: &SimulatedNode) -> bool {
        self.node.network.connected().contains(&other.node.id)
    }

    /// Stops the node as its owner would.
    pub async fn close(&self) {
        let node = self.node.clone();
        self.handle.spawn(async move { node.close().await }).await.unwrap().unwrap();
    }

    /// Nothing in the machine moves for this long, as in a computer that is suspended.
    pub fn freeze(&self, time: Duration) {
        let (stopped, end) = (Arc::new(AtomicUsize::new(0)), Instant::now() + time);
        // Whichever thread takes one of these is busy until the end.
        while stopped.load(Ordering::SeqCst) < THREADS {
            let stopped = stopped.clone();
            self.handle.spawn(async move {
                stopped.fetch_add(1, Ordering::SeqCst);
                thread::sleep(end.saturating_duration_since(Instant::now()));
            });
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Switches the machine off without any warning.
    pub fn pull_the_plug(self) {
        self.fall_asleep();
    }

    /// The same, but then someone switches it on again.
    pub async fn crash_and_start_again(self) -> SimulatedNode {
        self.fall_asleep().wake_up().await
    }

    /// To the others, a machine that is asleep looks like one that is off.
    pub fn fall_asleep(self) -> SleepingMachine {
        // A program that ends closes its conversations, and the others would hear it. One
        // that has lost its power says nothing.
        if self.runtime.is_some() {
            self.freeze(TIME_TO_BE_FORGOTTEN);
        }
        self.node.lock.unlock().unwrap();
        SleepingMachine { machine: self.machine, folder: self.folder.clone() }
    }
}

impl SleepingMachine {
    pub async fn wake_up(self) -> SimulatedNode {
        self.machine.start_in(self.folder).await
    }
}

impl Drop for SimulatedNode {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl FinishedJob {
    /// How many units, or rounds, were already done when this job went on.
    pub fn done_before(&self) -> usize {
        let going_on = self.lines.iter().find_map(|line| line.strip_prefix("going on: "));
        let done = going_on.unwrap_or_else(|| panic!("it did not go on: {:?}", self.lines));
        done.split(' ').next().unwrap().parse().unwrap()
    }

    pub fn units_started_on(&self, name: &str) -> usize {
        self.times_shown(&format!("on {name}: started"))
    }

    pub fn has_shown(&self, text: &str) -> bool {
        self.times_shown(text) > 0
    }

    pub fn times_shown(&self, text: &str) -> usize {
        self.lines.iter().filter(|line| line.contains(text)).count()
    }
}

/// How many units of a job are done, or rounds if it has any. A test should wait for at
/// least as many as it needs, never for an exact number: a virtual computer, like those
/// of GitHub, can stop for a moment, and when the test looks again there is one more.
/// If it needs a job that is still running, some tenths of a second should be left.
pub fn done_so_far(job: &jobs::Job) -> usize {
    let report = job.progress.report();
    if matches!(job.manifest.work, Work::Rounds { .. }) {
        return report.rounds_over() as usize;
    }
    let is_done = |unit: &&UnitState| matches!(unit, UnitState::DoneBy(_));
    report.rounds.iter().flatten().filter(is_done).count()
}

pub fn has_said(job: &jobs::Job, text: &str) -> bool {
    job.progress.report().lines.iter().any(|line| line.contains(text))
}

/// Waits for a job to end. If it never does, its test should fail instead of
/// waiting forever. Some tests have a clock of their own, on which hours pass at
/// once, so this looks at the real one.
async fn end_of(job: &jobs::Job) -> End {
    let start = Instant::now();
    while start.elapsed() < LONGEST_JOB {
        let end = job.progress.wait_for_the_end();
        if let Ok(end) = tokio::time::timeout(Duration::from_secs(1), end).await {
            return end;
        }
    }
    panic!("this job does not end: {:#?}", job.progress.report().lines);
}

/// Waits until the node says that a job has ended.
pub async fn next_end(ended: &mut broadcast::Receiver<Arc<jobs::Job>>) -> Arc<jobs::Job> {
    let job = tokio::time::timeout(LONGEST_JOB, ended.recv()).await;
    job.expect("the node does not say that any job has ended").unwrap()
}

fn names(machines: &[&str]) -> Vec<String> {
    machines.iter().map(ToString::to_string).collect()
}

/// Describes a network card with a cable, as Linux does.
fn describe_card(card: &Path, address: &str) {
    fs::create_dir_all(card.join("device/power")).unwrap();
    for (file, content) in
        [("address", address), ("carrier", "1"), ("device/power/wakeup", "enabled")]
    {
        fs::write(card.join(file), content).unwrap();
    }
}

/// Changes a file, as an owner does with an editor.
pub fn edit(file: &Path, before: &str, after: &str) {
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains(before), "{text}");
    fs::write(file, text.replace(before, after)).unwrap();
}

/// Makes two nodes trust each other, and waits until they are connected.
pub async fn introduce(one: &SimulatedNode, other: &SimulatedNode) {
    one.trust(other);
    other.trust(one);
    let are_connected = || one.is_connected_to(other) && other.is_connected_to(one);
    wait_until("the nodes to be connected", are_connected).await;
}

pub async fn wait_until(what: &str, condition: impl Fn() -> bool) {
    wait_until_seen(what, || ready(condition())).await;
}

/// The same, for what our owner sees only after asking the node.
pub async fn wait_until_seen<Look: Future<Output = bool>>(what: &str, look: impl Fn() -> Look) {
    for _ in 0..3000 {
        if look().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("waited too long for {what}");
}

/// Waits until a job has said this. If it does not, shows what it has said instead.
pub async fn wait_to_hear(job: &jobs::Job, news: &str) {
    for _ in 0..3000 {
        if has_said(job, news) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nobody has said \"{news}\": {:#?}", job.progress.report().lines);
}

/// What a machine as fast as this says when it is ready for a unit.
pub fn your_turn(speed: f64) -> Message {
    Message::YourTurn(MachineInfo { device: Device::Cpu, kind: "pc".into(), speed })
}

/// What a machine offers that has room for everything.
pub fn an_offer(speed: f64) -> Message {
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed };
    Message::Offer(Offer { machine, share: 1.0, cpus: 64, memory: Size::gigabytes(64) })
}

/// A unit to send by hand, without a job.
pub fn unit_with(files: &[UnitFile]) -> WorkUnit {
    let limits = Limits::default();
    WorkUnit {
        job: "job".into(),
        unit: 0,
        units: 2,
        round: 0,
        seed: 0,
        needs: Needs { image: "fake".into(), libraries: None, files: Size(0), limits },
        run: vec!["infer".into()],
        files: files.into(),
        errand: None,
    }
}

/// How far the state at the end of a training is from a perfect one.
pub fn remaining_error(results: &Path) -> f32 {
    let state = fs::read(results.join("state").join(STATE)).unwrap();
    distance_from_target(&read_weights(&state).unwrap())
}
