//! What happens while someone waits. These tests have a clock of their own, on
//! which hours pass at once.

use std::fs;
use std::time::Duration;

use mulo::job::{Limits, UnitFile};
use mulo::net;
use mulo::net::protocol::{Conversation, Message};
use mulo::quantity::Size;
use mulo::settings::Changes;
use mulo::store::Store;
use tempfile::TempDir;
use tokio::time::{Instant, sleep};

use crate::series::write_next_to;
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, has_said, unit_with, wait_until,
};

const JOB: Job =
    Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 2", limits: "", verify: "" };
/// Only one machine at a time can do it, and it takes ten seconds.
const TRAINING: Job = Job {
    run: r#"["train", "20000"]"#,
    work: "kind = \"rounds\"\nrounds = 1\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 2",
    verify: "",
};

#[tokio::test(start_paused = true)]
async fn a_machine_that_refused_is_asked_again_in_case_its_owner_lends_more() {
    let laptop = Machine::named("laptop").start_alone().await;
    let change_of_mind = async {
        sleep(Duration::from_secs(300)).await;
        let longer = Changes { longest: Some("3h".parse().unwrap()), ..Default::default() };
        laptop.node.share(&longer).unwrap();
    };
    let long_units = Job { limits: "timeout = \"2h\"", ..JOB };
    let (job, ()) = tokio::join!(laptop.submit(long_units), change_of_mind);
    let job = job.unwrap();
    assert_eq!(job.times_shown("not using laptop: it lends itself for 1h at most"), 1);
    assert_eq!(job.times_shown("waiting for a node that can run this job"), 1);
    assert_eq!(job.units_started_on("laptop"), 2);
}

/// A machine says what it could do only when it is asked.
#[tokio::test(start_paused = true)]
async fn a_training_that_waits_soon_knows_that_the_owner_lends_more() {
    let laptop = Machine::named("laptop").start_alone().await;
    let lend = |cpus| {
        laptop.node.share(&Changes { cpus: Some(cpus), ..Default::default() }).unwrap();
    };
    lend(2);
    let long = Job { run: r#"["train", "2000000"]"#, ..TRAINING };
    let [_first, second] = [(); 2].map(|()| laptop.start_job(long));
    wait_until("the second to wait", || second.describe() == "waiting for job 1").await;
    lend(4);
    sleep(Duration::from_secs(61)).await;
    assert!(has_said(&second, "on laptop: started"), "{:?}", second.progress.report().lines);
}

/// A training leaves a moment to those that were sent before it, so that they choose
/// first. But these have nothing to choose.
#[tokio::test(start_paused = true)]
async fn a_training_does_not_wait_for_one_that_has_ended_or_cannot_begin() {
    let laptop = Machine::named("laptop").start_alone().await;
    let starts_at_once = async || {
        let (start, job) = (Instant::now(), laptop.start_job(TRAINING));
        wait_until("it to start", || has_said(&job, "on laptop: started")).await;
        assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
        job
    };
    let manifest = laptop.write_manifest(TRAINING);
    laptop.start_from(&manifest).unwrap();
    // This one needs what the first makes, and there is room for one more.
    let waiting = laptop.start_from(&write_next_to(&manifest, "job.toml/state")).unwrap();
    starts_at_once().await;
    assert_eq!(waiting.describe(), "waiting for job 1");
    for job in laptop.node.jobs.list() {
        laptop.wait_for(job.number).await.unwrap();
    }
    starts_at_once().await;
}

/// Without this, a problem that lasts a minute would cost a night.
#[tokio::test(start_paused = true)]
async fn a_machine_that_keeps_failing_is_tried_again_after_longer_and_longer_rests() {
    let laptop = Machine::named("laptop").start_alone().await;
    let one_at_a_time = Job { run: r#"["infer", "2000"]"#, limits: "cpus = 4", ..JOB };
    let job = laptop.start_job(one_at_a_time);
    wait_until("the first result", || done_so_far(&job) >= 1).await;

    // Its disk is away for five minutes.
    let (files, elsewhere) = (laptop.node.folder.join("files"), laptop.node.folder.join("away"));
    fs::rename(&files, &elsewhere).unwrap();
    sleep(Duration::from_secs(300)).await;
    fs::rename(&elsewhere, &files).unwrap();

    let job = laptop.wait_for(job.number).await.unwrap();
    let rests: Vec<_> = job.lines.iter().filter(|line| line.contains("in a row")).collect();
    assert_eq!(rests.len(), 3, "{:?}", job.lines);
    for (rest, expected) in rests.iter().zip([
        "it failed 2 times in a row, and will be asked again in 60 seconds: ",
        "it failed 3 times in a row, and will be asked again in 2 minutes: ",
        "it failed 4 times in a row, and will be asked again in 4 minutes: ",
    ]) {
        assert!(rest.contains(expected), "{rest}");
    }
}

#[tokio::test(start_paused = true)]
async fn whoever_waits_for_a_busy_machine_knows_why_nothing_happens() {
    let laptop = Machine::named("laptop").start_alone().await;
    let long = Job { run: r#"["train", "100000"]"#, limits: "cpus = 4", ..JOB };
    let later = async {
        sleep(Duration::from_secs(1)).await;
        laptop.submit(JOB).await
    };
    let (_, job) = tokio::join!(laptop.submit(long), later);
    assert!(job.unwrap().has_shown("waiting for our turn on laptop"));
}

/// The turn usually comes at once, so there would be nothing to say.
#[tokio::test(start_paused = true)]
async fn a_job_says_that_it_waits_for_its_turn_only_after_five_seconds() {
    let laptop = Machine::named("laptop").start_alone().await;
    let ten_seconds = Job { run: TRAINING.run, limits: "cpus = 4", ..JOB };
    let units = "kind = \"map\"\nunits = 3";
    let job = laptop.start_job(Job { run: r#"["train", "4000"]"#, work: units, ..ten_seconds });
    wait_until("the first unit to start", || has_said(&job, "unit 0 on laptop: started")).await;
    // By now the job has already asked for its second turn, but not for the third.
    laptop.start_job(ten_seconds);
    wait_until("the other job to start", || done_so_far(&job) == 2).await;
    for (seconds, is_waiting) in [(4, false), (2, true)] {
        sleep(Duration::from_secs(seconds)).await;
        assert_eq!(has_said(&job, "waiting for our turn on laptop"), is_waiting);
    }
}

/// The other job has kept it waiting, and not the machine.
#[tokio::test(start_paused = true)]
async fn a_training_that_comes_after_another_does_not_wait_for_a_turn_too() {
    let laptop = Machine::named("laptop").start_alone().await;
    let [_first, second] =
        [(); 2].map(|()| laptop.start_job(Job { limits: "cpus = 4", ..TRAINING }));
    let second = laptop.wait_for(second.number).await.unwrap();
    let said = ["waiting for job 1", "waiting for our turn"].map(|text| second.times_shown(text));
    assert_eq!(said, [1, 0], "{:?}", second.lines);
}

#[tokio::test(start_paused = true)]
async fn whoever_gets_a_turn_and_does_not_use_it_loses_it() {
    let laptop = Machine::named("laptop").start_alone().await;
    let stranger = iroh::SecretKey::generate().public();
    let (mut ours, theirs) = Conversation::within_this_node();
    let serving = net::answer(&laptop.node, stranger, theirs);
    let hogging = async {
        let mut needs = unit_with(&[]).needs;
        needs.limits = Limits { cpus: 4, ..Default::default() };
        ours.say(&Message::AskForTurn(needs)).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
        // It never says which unit to run.
        ours
    };
    let (result, _ours) = tokio::join!(serving, hogging);
    result.unwrap();
    laptop.submit(Job { limits: "cpus = 4", ..JOB }).await.unwrap();
}

/// A file that only the requester has.
fn one_file() -> (TempDir, Store, UnitFile) {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::open(folder.path().to_owned(), Size(1 << 20)).unwrap();
    let (hash, size) = store.add(b"something to compute".as_slice()).unwrap();
    (folder, store, UnitFile { path: "in/file".into(), hash, size })
}

/// A file that nobody has. At the lowest speed that is allowed, it would take
/// more than ten minutes to arrive.
fn large_file() -> UnitFile {
    let hash = "0".repeat(64).parse().unwrap();
    UnitFile { path: "in/large".into(), hash, size: 400_000_000 }
}

/// Sends a unit to a machine, up to when the machine asks for its file.
async fn send_unit_with(file: &UnitFile, machine: &SimulatedNode) -> Conversation {
    let (mut ours, theirs) = Conversation::within_this_node();
    let (node, stranger) = (machine.node.clone(), iroh::SecretKey::generate().public());
    tokio::spawn(async move { net::answer(&node, stranger, theirs).await });
    let unit = unit_with(std::slice::from_ref(file));
    ours.say(&Message::AskForTurn(unit.needs.clone())).await.unwrap();
    assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
    ours.say(&Message::Run(Box::new(unit))).await.unwrap();
    sleep(Duration::from_secs(1)).await;
    ours
}

#[tokio::test(start_paused = true)]
async fn units_that_start_together_get_only_once_the_files_that_they_share() {
    let laptop = Machine::named("laptop").start_alone().await;
    let (_folder, store, file) = one_file();
    let mut first = send_unit_with(&file, &laptop).await;
    let mut second = send_unit_with(&file, &laptop).await;
    first.hand_over(&[file], &store).await.unwrap();
    let Message::SendFiles(missing) = second.hear().await.unwrap() else { panic!("no answer") };
    assert!(missing.is_empty(), "it asks for them again: {missing:?}");
}

#[tokio::test(start_paused = true)]
async fn a_unit_gets_its_files_by_itself_if_another_takes_too_long() {
    let laptop = Machine::named("laptop").start_alone().await;
    let (_folder, store, file) = one_file();
    let _slow = send_unit_with(&large_file(), &laptop).await;
    let mut second = send_unit_with(&file, &laptop).await;
    second.hand_over(std::slice::from_ref(&file), &store).await.unwrap();
    assert!(matches!(second.hear().await.unwrap(), Message::Started));
}

#[tokio::test(start_paused = true)]
async fn a_unit_that_has_all_its_files_does_not_wait_for_those_of_others() {
    let laptop = Machine::named("laptop").start_alone().await;
    let _slow = send_unit_with(&large_file(), &laptop).await;
    let start = Instant::now();
    laptop.submit(JOB).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(10), "it took {:?}", start.elapsed());
}
