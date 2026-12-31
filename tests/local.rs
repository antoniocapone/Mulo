//! Runs real jobs in real containers, on this machine only.
//!
//! These tests need Docker and the "torch" image, so they run on request. Two
//! of them also need the Internet:
//!
//!     cargo test --test local -- --ignored

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mulo::commands;
use mulo::job::{Manifest, UnitFile, WorkUnit};
use mulo::jobs;
use mulo::machine::Device;
use mulo::net::protocol::{Conversation, Message};
use mulo::net::{self, NetworkOptions};
use mulo::new_job;
use mulo::node::Node;
use mulo::progress::End;
use mulo::quantity::TimeSpan;
use mulo::runner::Outcome;
use mulo::screen::Screen;
use mulo::settings::Changes;
use mulo::store::Store;
use safetensors::{SafeTensors, tensor::TensorView};
use tempfile::TempDir;
use tokio::process::Child;
use tokio::runtime::Handle;

/// Far more than any of these jobs takes, even on a slow machine.
const LONGEST_JOB: Duration = Duration::from_secs(10 * 60);
const ENDLESS: &str = "while True: pass";
/// Each round depends on the one before, and takes a second.
const TRAINING: &str = r#"
import json, os, pathlib, time
import numpy as np
from safetensors.numpy import load_file, save_file

before = pathlib.Path("/in/state/state.safetensors")
weights = load_file(before)["weights"] if before.exists() else np.zeros(1000)
step = np.random.default_rng(int(os.environ["MULO_ROUND"])).normal(size=1000)
time.sleep(1)
save_file({"weights": np.tanh(weights + step)}, "/out/state.safetensors")
json.dump(time.time(), open("/out/time.json", "w"))
"#;
/// What the check of the YOLO example says of two networks: the one that a
/// round began with, and one that is a little different.
const YOLO_CHECK: &str = r#"
import json, pathlib
from safetensors.torch import load_file, save_file
from check import find_fault

before = pathlib.Path("/in/state/state.safetensors")
tensors = load_file(before)
tensors["network.model.0.conv.weight"] *= 1.001
after = pathlib.Path("/tmp/after.safetensors")
save_file(tensors, after)
json.dump([find_fault(before, before), find_fault(before, after)], open("/out/faults.json", "w"))
"#;

struct TestNode {
    folder: TempDir,
    node: Arc<Node>,
}

impl TestNode {
    /// Starts a node that lends the whole machine. If it has only two processors,
    /// half of them is not enough for the examples.
    async fn start() -> TestNode {
        let folder = tempfile::tempdir().unwrap();
        let alone = NetworkOptions { port: 0, discover: false, ..Default::default() };
        let node = Node::start(&folder.path().join("node"), &alone).await.unwrap();
        let (cpus, memory) = (Some(node.machine.cpus), Some(node.machine.memory));
        node.share(&Changes { cpus, memory, ..Default::default() }).unwrap();
        TestNode { folder, node }
    }

    /// Runs a Python program as a job with a single unit. Returns the folder
    /// with its results, or why it failed.
    async fn run_script(&self, name: &str, script: &str, limits: &str) -> Result<PathBuf, String> {
        let results = self.run(&write_job(self.folder.path(), name, script, limits)).await?;
        Ok(results.join("unit-0"))
    }

    /// Runs the check of a job on this state, as if a worker had sent it.
    async fn check(&self, manifest: &Manifest, state: &[u8]) -> Result<(), String> {
        let check = manifest.verify.check.clone().unwrap();
        let mut unit = unit_of(manifest, check, &self.node.store);
        let (hash, size) = self.node.store.add(state).unwrap();
        let result = UnitFile { path: "in/result/checkpoint.safetensors".into(), hash, size };
        unit.files = unit.files.iter().cloned().chain([result]).collect();
        match self.node.runner.run(&unit, Device::Cpu, &Screen::default()).await.unwrap() {
            Outcome::Finished { .. } => Ok(()),
            Outcome::Failed { reason, .. } => Err(reason),
        }
    }

    /// Starts a unit that never stops writing, for someone who never reads.
    async fn run_for_a_stranger_who_does_not_listen(&self, limits: &str) -> Conversation {
        let folder = self.folder.path();
        let script = write_job(folder, "chatty", "while True: print('x' * 400)", limits);
        let manifest = Manifest::read(&script).unwrap();
        let unit = unit_of(&manifest, manifest.job.run.clone(), &self.node.store);

        let (mut ours, theirs) = Conversation::within_this_node();
        let (node, stranger) = (self.node.clone(), iroh::SecretKey::generate().public());
        tokio::spawn(async move { net::answer(&node, stranger, theirs).await });
        ours.say(&Message::AskForTurn(unit.needs.clone())).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
        ours.say(&Message::Run(Box::new(unit.clone()))).await.unwrap();
        ours.hand_over(&unit.files, &self.node.store).await.unwrap();
        wait_for_a_running_unit(folder).await;
        ours
    }

    fn start_job(&self, manifest: &Path) -> Arc<jobs::Job> {
        jobs::start(&self.node, manifest, None, &jobs::Options::default()).unwrap()
    }

    /// Runs a job. Returns the folder with its results, or why it failed.
    async fn run(&self, manifest: &Path) -> Result<PathBuf, String> {
        let job = self.start_job(manifest);
        let end = tokio::time::timeout(LONGEST_JOB, job.progress.wait_for_the_end()).await;
        match end.expect("the job waits for something that never happens") {
            End::Done => Ok(job.results.clone()),
            End::Failed(reason) => Err(reason),
            end => panic!("nobody should have stopped this job: {end:?}"),
        }
    }
}

/// A container is removed in the background, and a test may end before that.
impl Drop for TestNode {
    fn drop(&mut self) {
        let clean = self.node.runner.stop_everything();
        let _ = tokio::task::block_in_place(|| Handle::current().block_on(clean));
    }
}

/// A node that runs as a program of its own, as it does for its owner.
struct RealNode {
    folder: TempDir,
}

impl RealNode {
    fn new() -> RealNode {
        RealNode { folder: tempfile::tempdir().unwrap() }
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mulo"));
        command.arg("--home").arg(self.folder.path().join("node")).args(arguments);
        command
    }

    /// Runs a command that takes time. It does not outlive the test.
    fn spawn(&self, arguments: &[&str]) -> Child {
        tokio::process::Command::from(self.command(arguments)).kill_on_drop(true).spawn().unwrap()
    }

    async fn start(&self) -> Child {
        let node = self.spawn(&["start", "--port", "0"]);
        wait_until("the node is ready", || self.jobs().is_some()).await;
        node
    }

    fn submit(&self, manifest: &Path, results: &Path) -> Child {
        self.spawn(&["submit", manifest.to_str().unwrap(), "--results", results.to_str().unwrap()])
    }

    /// What "mulo jobs" says, if the node is running.
    fn jobs(&self) -> Option<String> {
        let output = self.command(&["jobs"]).output().unwrap();
        output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
    }
}

/// Writes a job with a single unit that runs a Python program.
fn write_job(folder: &Path, name: &str, script: &str, limits: &str) -> PathBuf {
    let job = folder.join(name);
    fs::create_dir_all(job.join("code")).unwrap();
    fs::write(job.join("code/script.py"), script).unwrap();
    let manifest = format!(
        "[job]\nname = \"{name}\"\nimage = \"torch\"\ncode = \"code\"\n\
         run = [\"python\", \"/job/script.py\"]\n\
         [work]\nkind = \"map\"\nunits = 1\n\
         [limits]\ngpu = \"never\"\ncpus = 1\n{limits}"
    );
    fs::write(job.join("job.toml"), manifest).unwrap();
    job.join("job.toml")
}

/// The first unit of a job, for tests that run it without a scheduler.
fn unit_of(manifest: &Manifest, run: Vec<String>, store: &Store) -> WorkUnit {
    let files = manifest.collect_files(store).unwrap();
    WorkUnit {
        job: manifest.job.name.clone(),
        unit: 0,
        units: 1,
        round: 0,
        seed: manifest.job.seed,
        needs: manifest.needs(&files).unwrap(),
        run,
        files: files.into(),
        errand: None,
    }
}

/// Counts the containers of the node in this folder, dead or alive.
fn containers_of(folder: &Path) -> usize {
    list_containers(folder, &["--all"]).len()
}

fn list_containers(folder: &Path, options: &[&str]) -> Vec<String> {
    let ours = format!("label={}", label_of(folder));
    let list = docker(&[&["ps", "--quiet", "--filter", &ours], options].concat());
    list.lines().map(str::to_owned).collect()
}

/// How the node in this folder marks its containers.
fn label_of(folder: &Path) -> String {
    format!("mulo.node={}", folder.join("node/units").display())
}

fn docker(arguments: &[&str]) -> String {
    let output = Command::new("docker").args(arguments).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// Waits until the node in this folder runs a unit. A dead container does not
/// count: it may be the one that measured the speed of the machine.
async fn wait_for_a_running_unit(folder: &Path) {
    wait_until("a unit runs", || list_containers(folder, &[]).len() == 1).await;
}

async fn wait_until_no_container_is_left(folder: &Path) {
    wait_until("no container is left", || containers_of(folder) == 0).await;
}

/// Waits until this command ends, and says whether all went well.
async fn went_well(mut command: Child) -> bool {
    let end = tokio::time::timeout(LONGEST_JOB, command.wait()).await;
    end.expect("the command waits for something that never happens").unwrap().success()
}

async fn wait_until(what: &str, is_true: impl Fn() -> bool) {
    for _ in 0..300 {
        if is_true() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("waited too long until {what}");
}

fn overlap(metrics: &Path) -> f64 {
    let metrics: serde_json::Value = serde_json::from_slice(&fs::read(metrics).unwrap()).unwrap();
    metrics["overlap"].as_f64().unwrap()
}

fn with_all_weights_at_zero(checkpoint: &[u8]) -> Vec<u8> {
    let tensors = SafeTensors::deserialize(checkpoint).unwrap();
    let zeros = vec![0; checkpoint.len()];
    let blank = |(name, tensor): (&str, TensorView)| {
        let (dtype, shape) = (tensor.dtype(), tensor.shape().to_vec());
        (name.to_owned(), TensorView::new(dtype, shape, &zeros[..tensor.data().len()]).unwrap())
    };
    safetensors::serialize(tensors.iter().map(blank), None).unwrap()
}

/// Copies an example, so that its results do not end up in the repository.
fn copy_of_the_example(name: &str, folder: &Path) -> PathBuf {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name);
    let copy = folder.join("examples").join(name);
    fs::create_dir_all(copy.join("code")).unwrap();
    for part in ["", "code"] {
        for entry in fs::read_dir(example.join(part)).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() {
                fs::copy(entry.path(), copy.join(part).join(entry.file_name())).unwrap();
            }
        }
    }
    copy
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unet_is_trained_and_then_used() {
    let test = TestNode::start().await;
    let example = copy_of_the_example("unet", test.folder.path());
    test.run(&example.join("draw.toml")).await.unwrap();

    // Two units per round, so that this also tries averaging.
    let train = fs::read_to_string(example.join("train.toml")).unwrap();
    let train = train.replace("rounds = 5", "rounds = 3").replace("units = 1", "units = 2");
    fs::write(example.join("train.toml"), train).unwrap();
    test.run(&example.join("train.toml")).await.unwrap();

    let results = test.run(&example.join("infer.toml")).await.unwrap();
    for unit in 0..4 {
        let overlap = overlap(&results.join(format!("unit-{unit}/metrics.json")));
        assert!(overlap > 0.8, "unit {unit} only reached {overlap}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_new_job_works_as_it_is() {
    let test = TestNode::start().await;
    let manifest = new_job::make(&test.folder.path().join("my-training")).unwrap();
    // Its ten rounds are all the same, and the second shows that they go on.
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("rounds = 10", "rounds = 2")).unwrap();

    let results = test.run(&manifest).await.unwrap();
    assert!(results.ends_with("my-training/results/my-training"));
    for folder in ["state", "best"] {
        assert!(results.join(folder).join("checkpoint.safetensors").exists());
    }
    let table = commands::metrics_of(&test.node, &[1]).await.unwrap();
    assert_eq!((table.names, table.rows.len()), (vec!["loss".into(), "accuracy".into()], 2));
}

/// The first round is the hardest to check, because nobody knows yet how good
/// the network can be.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn the_unet_example_refuses_checkpoints_that_are_not_trained() {
    let test = TestNode::start().await;
    let example = copy_of_the_example("unet", test.folder.path());
    test.run(&example.join("draw.toml")).await.unwrap();

    let train = fs::read_to_string(example.join("train.toml")).unwrap();
    let train = train.replace("rounds = 5", "rounds = 1");
    let train_for = async |steps: &str| {
        let train = train.replace("\"100\"", &format!("\"{steps}\""));
        let manifest = example.join(format!("train-{steps}.toml"));
        fs::write(&manifest, train.replace("unet-train", &format!("unet-{steps}"))).unwrap();
        let results = test.run(&manifest).await.unwrap();
        fs::read(results.join("state/checkpoint.safetensors")).unwrap()
    };
    let (trained, untouched) = tokio::join!(train_for("100"), train_for("0"));

    let invented = with_all_weights_at_zero(&trained);

    // The file only names the job that made the data. This one knows where they are.
    let manifest = test.node.jobs.list().pop().unwrap().manifest.clone();
    let (trained, untouched, invented) = tokio::join!(
        test.check(&manifest, &trained),
        test.check(&manifest, &untouched),
        test.check(&manifest, &invented),
    );
    assert_eq!(trained, Ok(()));
    assert!(untouched.unwrap_err().contains("the network has not changed"));
    assert!(invented.unwrap_err().contains("the loss on unseen pictures went from"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unit_is_locked_in() {
    let test = TestNode::start().await;
    let script = r#"
import json, os, pathlib, resource, socket

def can(action):
    try:
        action()
        return True
    except OSError:
        return False

json.dump({
    "reach the network": can(lambda: socket.create_connection(("1.1.1.1", 53), timeout=2)),
    "write its own code": can(lambda: pathlib.Path("/job/x").write_text("x")),
    "write its inputs": can(lambda: pathlib.Path("/in/x").write_text("x")),
    "write the system": can(lambda: pathlib.Path("/usr/x").write_text("x")),
    "become root": can(lambda: os.setuid(0)),
    "leave a virtual machine": can(lambda: socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)),
    "see Docker": os.path.exists("/var/run/docker.sock"),
    "see Windows": os.path.exists("/run/WSL"),
    "be the owner": os.getuid() == 0,
    "leave a copy of its memory": resource.getrlimit(resource.RLIMIT_CORE) != (0, 0),
}, open("/out/allowed.json", "w"))
"#;
    let results = test.run_script("locked", script, "").await.unwrap();
    let allowed = fs::read_to_string(results.join("allowed.json")).unwrap();
    assert!(!allowed.contains("true"), "{allowed}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unit_that_breaks_a_limit_is_stopped() {
    let test = TestNode::start().await;
    let too_long = test.run_script("slow", "import time; time.sleep(60)", "timeout = \"2s\"");
    let too_big = test.run_script("big", "x = b'1' * (1 << 30)", "memory = \"256MB\"");
    let too_much = test.run_script(
        "much",
        "import time\nfor n in range(40):\n    open(f'/out/{n}.npy', 'wb').write(b'1' * 10**7)\n    time.sleep(0.5)",
        "results = \"20MB\"",
    );
    let crash = test.run_script("crash", "print('hello'); 1 / 0", "");
    let code = test.run_script("code", "open('/out/model.pkl', 'w').write('x')", "");
    let (too_long, too_big, too_much, crash, code) =
        tokio::join!(too_long, too_big, too_much, crash, code);

    for (result, explanation) in [
        (too_long, "stopped after 2s"),
        (too_big, "using more than the 256MB of memory"),
        (too_much, "wrote more than 20MB"),
        (crash, "ZeroDivisionError"),
        (code, "\"model.pkl\" is refused"),
    ] {
        let error = result.unwrap_err();
        assert!(error.contains(explanation), "expected \"{explanation}\" in: {error}");
    }
    wait_until_no_container_is_left(test.folder.path()).await;
}

/// It waits for a machine that never comes, and is tried here in the meantime. Whoever has
/// more memory may be able to run it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_mistake_in_a_script_is_found_while_the_job_waits() {
    let test = TestNode::start().await;
    let pc = iroh::SecretKey::generate().public();
    let options = jobs::Options { only_on: [pc].into(), ..Default::default() };
    let start = |name, script, limits| {
        let manifest = write_job(test.folder.path(), name, script, limits);
        jobs::start(&test.node, &manifest, None, &options).unwrap()
    };
    let big = start("big", "x = b'1' * (1 << 30)", "memory = \"256MB\"");
    let crash = start("crash", "print('hello'); 1 / 0", "");
    let end = tokio::time::timeout(LONGEST_JOB, crash.progress.wait_for_the_end()).await;
    let End::Failed(error) = end.unwrap() else { panic!("it should have failed") };
    assert!(error.contains("ZeroDivisionError") && error.contains("tried on this"), "{error}");
    wait_until_no_container_is_left(test.folder.path()).await;
    assert!(!big.has_ended(), "{:?}", big.progress.report().end);
}

/// A progress bar is a line that does not end until all is done.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_progress_bar_is_seen_while_it_moves() {
    let test = TestNode::start().await;
    let script = r#"
import sys, time

for step in range(5):
    bar = f"\r{25 * step:3}%|\x1b[32m{'#' * step:<4}\x1b[0m|"
    print(bar, end="", file=sys.stderr, flush=True)
    time.sleep(0.5)
# This would clear the terminal of whoever is watching, and give its window another name.
print("\x1b[2J\x1b]0;mine\x07that is all")
open("/out/end.json", "w").write("1")
"#;
    let job = test.start_job(&write_job(test.folder.path(), "bar", script, ""));
    job.terminal.wait_for_a_screen().await;
    let screen = job.terminal.find(1).unwrap().screen;
    let (mut reader, mut bars) = (screen.read(), BTreeSet::new());
    let end = loop {
        tokio::select! {
            update = reader.next() => bars.extend(update.unfinished),
            end = job.progress.wait_for_the_end() => break end,
        }
    };
    assert!(matches!(end, End::Done), "{end:?}");
    assert!(bars.len() >= 3, "{bars:?}");
    let lines = screen.after(0).0.lines;
    assert_eq!(lines[1..], ["that is all", "100%|\x1b[32m####\x1b[0m|"]);
}

/// Python needs a moment before it can say anything, but other programs do not.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn the_only_word_of_a_program_that_ends_at_once_is_heard() {
    let test = TestNode::start().await;
    let manifest = write_job(test.folder.path(), "short", "", "");
    let text = fs::read_to_string(&manifest).unwrap();
    let run = r#"["sh", "-c", "echo hello; echo 1 > /out/end.json"]"#;
    let text = text.replace(r#"["python", "/job/script.py"]"#, run);
    fs::write(&manifest, text.replace("units = 1", "units = 5")).unwrap();
    test.run(&manifest).await.unwrap();
    let job = &test.node.jobs.list()[0];
    let hellos = job.progress.report().lines.iter().filter(|line| line.ends_with("hello")).count();
    assert_eq!(hellos, 5, "{:#?}", job.progress.report().lines);
}

/// A program that prints has to wait until someone takes what it says.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_script_that_prints_too_fast_is_not_slowed_down() {
    let test = TestNode::start().await;
    let script = r#"
import json, time

start = time.monotonic()
for line in range(100_000):
    print("line", line, flush=True)
json.dump(time.monotonic() - start, open("/out/seconds.json", "w"))
"#;
    let start = Instant::now();
    let results = test.run_script("shouts", script, "").await.unwrap();
    let seconds = fs::read_to_string(results.join("seconds.json")).unwrap();
    println!("100,000 lines took {seconds} s");
    assert!(seconds.parse::<f64>().unwrap() < 10.0, "{seconds}");
    // Docker keeps what we have not taken yet, and the unit does not end before we have.
    assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    let screen = test.node.jobs.list()[0].terminal.find(1).unwrap().screen;
    assert_eq!(screen.after(0).0.lines.last().unwrap(), "line 99999");
}

/// Linux also counts the files that a unit has just written, but does not need to.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn our_owner_hears_how_much_memory_a_unit_has_held() {
    let test = TestNode::start().await;
    let script = "import numpy, time\n\
                  held = numpy.ones(300 << 20, dtype='uint8')\n\
                  numpy.save('/out/large.npy', held)\n\
                  time.sleep(6)";
    test.run_script("holds", script, "").await.unwrap();
    let said_by = |job: &jobs::Job| {
        job.progress.report().lines.iter().cloned().collect::<Vec<_>>().join("\n")
    };
    let lines = said_by(&test.node.jobs.list()[0]);
    let (_, rest) = lines.split_once("nor more than ").unwrap_or_else(|| panic!("{lines}"));
    let (held, _) = rest.split_once(" MB of memory, of 2GB").unwrap_or_else(|| panic!("{rest}"));
    assert!((300..400).contains(&held.parse().unwrap()), "{held}");

    test.run_script("short", "open('/out/a.json', 'w').write('1')", "").await.unwrap();
    let lines = said_by(&test.node.jobs.list()[1]);
    assert!(lines.contains("no unit took more than") && !lines.contains("memory"), "{lines}");
}

/// Without care, a worker would be too busy telling the requester what the unit
/// prints to look at the time.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unit_is_stopped_in_time_even_if_its_requester_does_not_listen() {
    let test = TestNode::start().await;
    let _stranger = test.run_for_a_stranger_who_does_not_listen("timeout = \"3s\"").await;
    wait_until_no_container_is_left(test.folder.path()).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unit_stops_at_once_when_the_owner_takes_the_machine_back() {
    let test = TestNode::start().await;
    let folder = test.folder.path();
    let _stranger = test.run_for_a_stranger_who_does_not_listen("").await;
    let (start, now) = (Instant::now(), Some(TimeSpan(0)));
    test.node.share(&Changes { stop_in: now, ..Default::default() }).unwrap();
    wait_until("no unit runs", || list_containers(folder, &[]).is_empty()).await;
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    // To delete what is left of it, a busy Docker needs some seconds more.
    wait_until_no_container_is_left(folder).await;
}

/// The unit itself has no network, so the node has to get the library before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker, the torch image and the Internet"]
async fn a_job_brings_a_library_that_its_image_does_not_have() {
    let test = TestNode::start().await;
    let script = "import einops, json; json.dump(einops.__version__, open('/out/v.json', 'w'))";
    let path = write_job(test.folder.path(), "with-library", script, "");
    let without = test.run(&path).await.unwrap_err();
    assert!(without.contains("No module named 'einops'"), "{without}");

    // This is not the latest version, so it only comes because the job wants it.
    let manifest = fs::read_to_string(&path).unwrap();
    let libraries = "libraries = [\"einops\"]\nversions = [\"einops==0.8.1\"]\ncode = ";
    fs::write(&path, manifest.replace("code = ", libraries)).unwrap();
    let results = test.run(&path).await.unwrap();
    assert_eq!(fs::read_to_string(results.join("unit-0/v.json")).unwrap(), "\"0.8.1\"");
}

/// This training is too short to learn anything, but it uses every part of the
/// example. Two units share each round, so that this also tries averaging.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker, the torch image and the Internet"]
async fn yolo_goes_on_from_round_to_round_and_is_then_used() {
    let test = TestNode::start().await;
    let example = copy_of_the_example("yolo", test.folder.path());
    let train = fs::read_to_string(example.join("train.toml")).unwrap();
    let train = train.replace("rounds = 6", "rounds = 2").replace("units = 1", "units = 2");
    let train = train.replace("\"5\", \"epochs=30\"", "\"1\", \"epochs=2\", \"fraction=0.2\"");
    fs::write(example.join("train.toml"), train).unwrap();
    let job = test.start_job(&example.join("train.toml"));
    let end = tokio::time::timeout(LONGEST_JOB, job.progress.wait_for_the_end()).await;
    assert_eq!(end, Ok(End::Done));
    // The second round goes on from the first, and does not begin again.
    for epoch in ["epoch 1 of 2", "epoch 2 of 2"] {
        let units = job.progress.report().lines.iter().filter(|line| line.contains(epoch)).count();
        assert_eq!(units, 2, "{epoch}");
    }

    let results = test.run(&example.join("find.toml")).await.unwrap();
    for unit in ["unit-0", "unit-1"] {
        let table = fs::read_to_string(results.join(unit).join("found.csv")).unwrap();
        assert!(table.starts_with("picture,name,confidence"), "{table}");
    }

    let find = fs::read_to_string(example.join("find.toml")).unwrap();
    let check = find.replace("find.py", "try_check.py").replace("yolo-find", "yolo-check");
    fs::write(example.join("check.toml"), check).unwrap();
    fs::write(example.join("code/try_check.py"), YOLO_CHECK).unwrap();
    let results = test.run(&example.join("check.toml")).await.unwrap();
    let faults = fs::read_to_string(results.join("unit-0/faults.json")).unwrap();
    assert_eq!(faults, r#"["the network has not changed", null]"#);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn cancelling_a_job_stops_its_units() {
    let test = TestNode::start().await;
    let folder = test.folder.path();
    let job = test.start_job(&write_job(folder, "endless", ENDLESS, ""));
    wait_for_a_running_unit(folder).await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
    wait_until_no_container_is_left(folder).await;
}

/// Docker goes on creating a container even when nobody waits for it any more.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_unit_cancelled_while_it_starts_leaves_nothing_behind() {
    let test = TestNode::start().await;
    let script = write_job(test.folder.path(), "endless", ENDLESS, "");
    let manifest = Manifest::read(&script).unwrap();
    let unit = unit_of(&manifest, manifest.job.run.clone(), &test.node.store);
    for milliseconds in (0..100).step_by(5) {
        let screen = Screen::default();
        let run = test.node.runner.run(&unit, Device::Cpu, &screen);
        let moment = Duration::from_millis(milliseconds);
        assert!(tokio::time::timeout(moment, run).await.is_err());
    }
    // Whatever is still on its way arrives in this time.
    tokio::time::sleep(Duration::from_secs(1)).await;
    wait_until_no_container_is_left(test.folder.path()).await;
}

/// This one uses the real commands, and stops the node as a system would.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn stopping_the_node_stops_its_units() {
    let mulo = RealNode::new();
    let folder = mulo.folder.path();
    let node = mulo.start().await;
    let job = mulo.submit(&write_job(folder, "endless", ENDLESS, ""), &folder.join("results"));
    wait_for_a_running_unit(folder).await;

    Command::new("kill").arg(node.id().unwrap().to_string()).status().unwrap();
    assert!(went_well(node).await);
    assert!(!went_well(job).await, "the job cannot have ended well");
    assert_eq!(containers_of(folder), 0);
}

/// A node that crashes may have just asked for a container. Docker goes on and
/// creates it, perhaps when the node is already back.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_container_that_comes_late_after_a_crash_is_removed_too() {
    let test = TestNode::start().await;
    let folder = test.folder.path();
    test.start_job(&write_job(folder, "endless", ENDLESS, ""));
    wait_for_a_running_unit(folder).await;

    let running = list_containers(folder, &[]);
    let image = docker(&["inspect", "--format", "{{.Image}}", &running[0]]);
    docker(&["create", "--label", &label_of(folder), image.trim(), "true"]);
    let only_the_unit_is_left = || list_containers(folder, &["--all"]) == running;
    assert!(!only_the_unit_is_left());
    wait_until("only the unit is left", only_the_unit_is_left).await;
    // They are removed one by one, so the unit could still be the next.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(only_the_unit_is_left());
}

/// Here the node has no time to do anything before it dies.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker and the torch image"]
async fn a_training_goes_on_after_a_crash_as_if_nothing_had_happened() {
    let mulo = RealNode::new();
    let folder = mulo.folder.path();
    let manifest = write_job(folder, "training", TRAINING, "");
    let rounds = "kind = \"rounds\"\nrounds = 3\nstate = \"state.safetensors\"";
    let text = fs::read_to_string(&manifest).unwrap().replace("kind = \"map\"", rounds);
    fs::write(&manifest, text).unwrap();
    let [whole, crashed] = ["whole", "crashed"].map(|name| folder.join(name));

    let mut node = mulo.start().await;
    assert!(went_well(mulo.submit(&manifest, &whole)).await);
    let job = mulo.submit(&manifest, &crashed);
    wait_until("the first round is saved", || crashed.join("state").exists()).await;
    wait_for_a_running_unit(folder).await;
    node.kill().await.unwrap();
    assert!(!went_well(job).await, "the job cannot have ended well");

    let first_round = || fs::read(crashed.join("round-0/unit-0/time.json")).unwrap();
    let time_of_the_first_round = first_round();
    let _node = mulo.start().await;
    wait_until("the job has ended", || !mulo.jobs().unwrap().contains("rounds done")).await;
    let state = |results: &Path| fs::read(results.join("state/state.safetensors")).unwrap();
    assert_eq!(state(&crashed), state(&whole));
    assert_eq!(first_round(), time_of_the_first_round, "it was not to be done again");
    wait_until_no_container_is_left(folder).await;
}
