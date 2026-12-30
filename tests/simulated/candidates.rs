//! What an owner sees before choosing a machine for a job.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mulo::candidates::{self, Candidates};
use mulo::commands::Request;
use mulo::job::UnitFile;
use mulo::jobs;
use mulo::net::speed::Line;
use mulo::net::waking::Waking;
use mulo::progress::UnitState;
use mulo::quantity::Hours;
use mulo::store::FileHash;

use crate::libraries::WITH_TIMM;
use crate::names::{OLD_VERSION, connect_to, say};
use crate::series::write_next_to;
use crate::simulation::{Job, Machine, SimulatedNode, edit, has_said, introduce, wait_until};
use crate::taking_back::take_back;

/// A round is a fifth of a second for a common machine, so all of it is ten minutes.
const TRAINING: Job = Job {
    run: r#"["train", "400"]"#,
    work: "kind = \"rounds\"\nrounds = 3000\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};
/// How much work a round is.
const ROUND: f64 = 400.0;
/// Its first round never ends.
const ENDLESS: Job = Job { run: r#"["train", "100000000"]"#, ..TRAINING };

const MULO_CHOOSES_PC: &str = "Mulo would choose pc now. To choose by yourself, add \"--on \
                               MACHINE\" to \"mulo submit\".";

/// What the terminal shows about each machine, and then below.
async fn candidates(laptop: &SimulatedNode, manifest: &Path, units: Option<u32>) -> Vec<String> {
    candidates_if(laptop, manifest, units, false).await
}

/// The same, for a job that comes before the others if it is the `first`.
async fn candidates_if(
    laptop: &SimulatedNode,
    manifest: &Path,
    units: Option<u32>,
    first: bool,
) -> Vec<String> {
    let request = Request::ShowCandidates { manifest: manifest.to_owned(), units, first };
    let answer = laptop.command(request).await.unwrap();
    // The names are in a column of their own.
    let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
    answer.lines().map(words).filter(|line| !line.is_empty()).collect()
}

/// A job that the laptop has already tried. Each unit of its last round was so much work,
/// and its owner knows it exactly: in a simulation nothing takes exactly as long as it
/// should.
async fn known_job(laptop: &SimulatedNode, job: Job<'_>, units: &[f64]) -> PathBuf {
    let manifest = laptop.write_manifest(job);
    let attempt = laptop.start_from_on(&["laptop"], &manifest).await;
    attempt.cancel();
    attempt.progress.wait_for_the_end().await;
    let state = UnitFile { path: "state".into(), hash: FileHash::of(b""), size: 1 };
    let units: Vec<_> = units.iter().map(|work| (laptop.node.id, *work)).collect();
    laptop.node.jobs.diary.round_is_over(attempt.number, 2999, &units, &state).unwrap();
    manifest
}

/// Adds a file of this size to the code of a job.
fn add_a_file(manifest: &Path, size: usize) {
    fs::write(manifest.with_file_name("code").join("words"), vec![7; size]).unwrap();
}

/// Sends a job that goes on until the end of the test.
async fn keep_busy(from: &SimulatedNode, machine: &str, job: Job<'_>) -> Arc<jobs::Job> {
    let job = from.start_job_on(&[machine], job).await;
    wait_until("it to start", || has_said(&job, "started")).await;
    job
}

#[tokio::test]
async fn an_owner_sees_where_a_training_would_end_first() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let small = Machine { cpus: 2, ..Machine::named("small") }.start().await;
    introduce(&laptop, &pc).await;
    introduce(&laptop, &small).await;

    let too_small = "small cannot run it: it lends 2 CPUs, but the job needs 4: its owner can \
                     change this with \"mulo share --cpus\"";
    let new = laptop.write_manifest(TRAINING);
    let expected =
        ["pc free, 20 times as fast as this machine", "laptop free", too_small, MULO_CHOOSES_PC];
    assert_eq!(candidates(&laptop, &new, None).await, expected);
    assert!(laptop.node.jobs.list().is_empty(), "looking does not send it");

    let known = known_job(&laptop, TRAINING, &[ROUND]).await;
    let expected = [
        "pc free, done in about 30 seconds",
        "laptop free, done in about 10 minutes",
        too_small,
        MULO_CHOOSES_PC,
    ];
    assert_eq!(candidates(&laptop, &known, None).await, expected);
    let job = laptop.start_from(&known).unwrap();
    wait_until("it to start there", || has_said(&job, "on pc: started")).await;
}

#[tokio::test]
async fn a_machine_that_is_busy_with_our_jobs_says_with_which() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let (new, known) =
        (laptop.write_manifest(TRAINING), known_job(&laptop, TRAINING, &[ROUND]).await);

    let whole = keep_busy(&laptop, "pc", ENDLESS).await.number;
    let on_the_pc = format!("pc after job {whole}, 20 times as fast as this machine");
    assert_eq!(candidates(&laptop, &new, None).await[0], on_the_pc);
    // Units that go everywhere do not wait for it, but take turns with its rounds.
    let together = format!("pc shared with job {whole}, 20 times as fast as this machine");
    assert_eq!(candidates(&laptop, &new, Some(2)).await[0], together);
    // Nobody knows for how long it would have to wait.
    let on_the_pc = format!("pc after job {whole}, then about 30 seconds");
    assert_eq!(candidates(&laptop, &known, None).await[0], on_the_pc);

    let split = Job { work: "kind = \"map\"\nunits = 2", ..ENDLESS };
    let split = keep_busy(&laptop, "laptop", split).await.number;
    let on_the_laptop = format!("laptop shared with job {split}, done in about 10 minutes");
    assert_eq!(candidates(&laptop, &known, None).await[1], on_the_laptop);

    laptop.node.jobs.find(whole).unwrap().cancel();
    laptop.node.jobs.find(whole).unwrap().progress.wait_for_the_end().await;
    assert_eq!(candidates(&laptop, &known, None).await[0], "pc free, done in about 30 seconds");
    let half = Job { limits: "cpus = 2", ..ENDLESS };
    let on_the_pc = keep_busy(&laptop, "pc", half).await;
    let new_half = laptop.write_manifest(half);
    let there_is_room =
        format!("pc shared with job {}, 20 times as fast as this machine", on_the_pc.number);
    assert_eq!(candidates(&laptop, &new_half, None).await[0], there_is_room);
    on_the_pc.cancel();
    let first = laptop.start_from_on(&["pc"], &known).await;
    wait_until("it to start", || has_said(&first, "started")).await;
    let on_the_pc = candidates(&laptop, &known, None).await.remove(0);
    let expected = format!("pc after job {}, done in about ", first.number);
    assert!(on_the_pc.starts_with(&expected), "{on_the_pc}");
}

#[tokio::test]
async fn an_owner_sees_how_soon_a_job_would_start_if_it_came_first() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let new = laptop.write_manifest(TRAINING);
    let long = keep_busy(&laptop, "pc", ENDLESS).await.number;
    let as_fast = "20 times as fast as this machine";
    let last = format!("pc after job {long}, {as_fast}");
    assert_eq!(candidates_if(&laptop, &new, None, false).await[0], last);
    let first = format!("pc after the round of job {long} that is running, {as_fast}");
    assert_eq!(candidates_if(&laptop, &new, None, true).await[0], first);
}

#[tokio::test]
async fn a_machine_that_others_use_takes_longer() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    let tablet = Machine::named("tablet").start().await;
    introduce(&pc, &laptop).await;
    introduce(&pc, &tablet).await;
    let known = known_job(&laptop, TRAINING, &[ROUND]).await;

    keep_busy(&tablet, "pc", ENDLESS).await;
    // It has half of the time for us.
    let shared = "pc shared with others, done in about 60 seconds";
    assert_eq!(candidates(&laptop, &known, None).await[0], shared);
    let new = laptop.write_manifest(TRAINING);
    let shared = "pc shared with others, 10 times as fast as this machine";
    assert_eq!(candidates(&laptop, &new, None).await[0], shared);
    pc.start_job(ENDLESS);
    wait_until("its owner to want it too", || pc.node.queue.units().waiting == 1).await;
    let seen = candidates(&laptop, &known, None).await;
    assert_eq!(seen[1], "pc busy with the jobs of its owner");
    assert!(seen[2].starts_with("Mulo would choose laptop now"), "{seen:?}");
}

#[tokio::test]
async fn of_a_job_that_is_split_an_owner_sees_how_long_a_unit_takes() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let work = TRAINING.work.replace("units = 1", "units = 2");
    let split = Job { work: &work, ..TRAINING };
    let manifest = known_job(&laptop, split, &[1200.0 * 2000.0; 2]).await;
    let together = "Its units would go to all those that can run it. To choose by yourself, add \
                    \"--on MACHINE\" to \"mulo submit\".";
    let expected = [
        "pc free, about 60 seconds for each unit",
        "laptop free, about 20 minutes for each unit",
        together,
    ];
    assert_eq!(candidates(&laptop, &manifest, None).await, expected);
    // Nobody has tried it as a whole.
    let expected = ["pc free, 20 times as fast as this machine", "laptop free", MULO_CHOOSES_PC];
    assert_eq!(candidates(&laptop, &manifest, Some(1)).await, expected);
}

/// They take a minute and a half to the pc, which needs half a minute for the training.
#[tokio::test]
async fn the_files_that_have_to_travel_count_too() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let line = Line { sending: Some(1000), receiving: None };
    laptop.node.network.traffic_with(pc.node.id).learn(line);
    let known = known_job(&laptop, TRAINING, &[ROUND]).await;
    add_a_file(&known, 90_000);
    let seen = candidates(&laptop, &known, None).await;
    assert_eq!(seen[0], "pc free, done in about 2 minutes");
    // Of a job that is split our owner sees how long the units take, once they are there.
    let work = TRAINING.work.replace("units = 1", "units = 2");
    let split = Job { work: &work, ..TRAINING };
    let split = known_job(&laptop, split, &[1200.0 * 2000.0; 2]).await;
    add_a_file(&split, 90_000);
    let seen = candidates(&laptop, &split, None).await;
    assert_eq!(seen[0], "pc free, about 60 seconds for each unit");
}

#[tokio::test]
async fn machines_are_compared_with_the_slowest_if_ours_cannot_run_the_job() {
    let laptop = Machine::named("laptop").start().await;
    let mac = Machine { speed: 3000.0, cpus: 8, ..Machine::named("mac") }.start().await;
    let tablet = Machine { cpus: 8, ..Machine::named("tablet") }.start().await;
    let old = Machine { speed: 1000.0, ..Machine::named("old") }.start().await;
    introduce(&laptop, &mac).await;
    introduce(&laptop, &tablet).await;
    introduce(&laptop, &old).await;
    let expected = [
        "mac free, 1.5 times as fast as this machine",
        "laptop free",
        "tablet free, as fast as this machine",
        "old free, 0.5 times as fast as this machine",
    ];
    let small = laptop.write_manifest(TRAINING);
    assert_eq!(candidates(&laptop, &small, None).await[..4], expected);

    let large = laptop.write_manifest(Job { limits: "cpus = 8", ..TRAINING });
    let seen = candidates(&laptop, &large, None).await;
    assert_eq!(seen[..2], ["mac free, 1.5 times as fast as tablet", "tablet free"]);
    let is_ours = |line: &String| line.starts_with("laptop cannot run it: it lends 4 CPUs");
    assert!(seen.iter().any(is_ours), "{seen:?}");

    let huge = laptop.write_manifest(Job { limits: "cpus = 64", ..TRAINING });
    let nobody = "None of them can run it now, so it would wait until one can.";
    assert_eq!(candidates(&laptop, &huge, None).await.last().unwrap(), nobody);
}

#[tokio::test]
async fn an_owner_also_sees_the_machines_that_cannot_be_used_now() {
    let laptop = Machine::named("laptop").start().await;
    let stranger = Machine::named("stranger").start().await;
    laptop.trust(&stranger);
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, OLD_VERSION).await;
    let has_answered = || {
        let problem = laptop.node.network.problem_with(stranger.node.id);
        problem.is_some() && !laptop.node.network.connected().is_empty()
    };
    wait_until("both of them to answer", has_answered).await;
    // This one has never been here, but its owner lets us wake it.
    let asleep = iroh::SecretKey::generate().public();
    laptop.node.ledger.trust(asleep, "attic", None).unwrap();
    let cards = vec!["3c:7c:3f:10:ab:01".parse().unwrap()];
    let waking = Waking { cards, hours: Hours::Always };
    laptop.node.ledger.remember_waking(asleep, Some(&waking)).unwrap();

    let seen = candidates(&laptop, &laptop.write_manifest(TRAINING), None).await;
    let too_old = "its version of Mulo is too old to say how fast it is";
    assert!(seen[0] == "laptop free" && seen[1].ends_with(too_old), "{seen:?}");
    let has = |start: &str| seen[2..].iter().any(|line| line.starts_with(start));
    assert!(has("stranger it does not trust this node yet: run \"mulo trust "), "{seen:?}");
    assert!(has("attic not around, but a job wakes it if it is asleep"), "{seen:?}");
}

#[tokio::test]
async fn a_machine_says_if_its_owner_takes_it_back_too_early() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { speed: 4000.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let known = known_job(&laptop, TRAINING, &[ROUND]).await;
    for (time, is_too_early) in [("4m", true), ("30m", false)] {
        take_back(&pc, time).await;
        let is_known = || laptop.node.network.availability_of(pc.node.id).time_left().is_some();
        wait_until("the laptop to know", is_known).await;
        let on_the_pc = candidates(&laptop, &known, None).await.remove(0);
        assert!(on_the_pc.starts_with("pc free, done in about 5 minutes"), "{on_the_pc}");
        assert_eq!(on_the_pc.contains(", but lent only until "), is_too_early, "{on_the_pc}");
    }
}

#[tokio::test]
async fn an_owner_sees_where_a_job_that_is_here_could_go_on() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let known = known_job(&laptop, TRAINING, &[ROUND]).await;
    let job = laptop.start_from_on(&["laptop"], &known).await;
    wait_until("the first round", || job.time_left().is_some()).await;
    let look = async || {
        let Candidates { machines, .. } = candidates::for_job(&laptop.node, &job).await.unwrap();
        machines.into_iter().map(|machine| format!("{} {}", machine.name, machine.words))
    };
    let seen: Vec<String> = look().await.collect();
    assert_eq!(seen[0], "pc free, done in about 30 seconds");
    // The laptop needs a little longer than it should.
    let is_there = seen[1].starts_with("laptop it is there now, about ");
    assert!(is_there && seen[1].ends_with(" minutes left"), "{seen:?}");

    job.cancel();
    job.progress.wait_for_the_end().await;
    // This is what the job would do if it went on.
    edit(&known, "rounds = 3000", "rounds = 30000");
    let seen: Vec<String> = look().await.collect();
    assert_eq!(seen[0], "pc free, done in about 5 minutes");
}

/// Its files are already there, but they would have to travel to any other machine.
#[tokio::test]
async fn where_a_job_is_only_the_rest_of_it_counts() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let known = known_job(&laptop, ENDLESS, &[ROUND]).await;
    add_a_file(&known, 9_000_000);
    let job = laptop.start_from_on(&["pc"], &known).await;
    wait_until("it to start", || !job.runs_on().is_empty()).await;
    // They would take longer than all of the training here.
    let line = Line { sending: Some(10_000), receiving: None };
    laptop.node.network.traffic_with(pc.node.id).learn(line);
    let machines = candidates::for_job(&laptop.node, &job).await.unwrap().machines;
    assert!(machines[0].words.starts_with("it is there now"), "{machines:?}");
}

#[tokio::test]
async fn the_rounds_that_are_over_do_not_count() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    // On the pc each round takes half a minute.
    let work = TRAINING.work.replace("rounds = 3000", "rounds = 4");
    known_job(&laptop, Job { work: &work, ..TRAINING }, &[1_200_000.0]).await;
    let job = laptop.node.jobs.list().pop().unwrap();
    for (round, time) in [(0, "90 seconds"), (1, "60 seconds"), (2, "30 seconds")] {
        job.progress.show_units(round, vec![UnitState::DoneBy(laptop.node.id)]);
        let machines = candidates::for_job(&laptop.node, &job).await.unwrap().machines;
        assert_eq!(machines[0].words, format!("free, done in about {time}"));
    }
    job.progress.show_units(3, vec![UnitState::DoneBy(laptop.node.id)]);
    let Candidates { machines, notes, .. } = candidates::for_job(&laptop.node, &job).await.unwrap();
    assert_eq!(machines[0].words, "free");
    let advice =
        "All its rounds are done. To go on, write a larger number of them in its manifest.";
    assert_eq!(notes, [advice]);
}

#[tokio::test]
async fn an_owner_knows_what_may_still_change() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    let job = laptop.start_from(&train).unwrap();
    let seen = candidates(&laptop, &next, None).await;
    let waits =
        format!("It waits for the results of job {}, and until then this may change.", job.number);
    assert!(seen.contains(&waits), "{seen:?}");
    let next = laptop.start_from(&next).unwrap();
    assert_eq!(candidates::for_job(&laptop.node, &next).await.unwrap().notes, [waits]);
    job.cancel();

    // Without its image, nobody can tell which libraries a job is going to need.
    let without_image = laptop.write_manifest(TRAINING);
    edit(&without_image, "\"fake\"", "\"not here\"");
    let seen = candidates(&laptop, &without_image, None).await;
    assert!(!seen.iter().any(|line| line.contains("It needs")), "{seen:?}");
    let manifest = laptop.write_manifest(WITH_TIMM);
    let gets = "It needs timm==1.0.32, which this machine gets when you send it. Only then each \
                of the others says whether its owner allows this.";
    let seen = candidates(&laptop, &manifest, None).await;
    assert!(seen.contains(&gets.into()) && seen[0].starts_with("pc free"), "{seen:?}");
    let job = laptop.start_from_on(&["laptop"], &manifest).await;
    laptop.wait_for(job.number).await.unwrap();
    let seen = candidates(&laptop, &manifest, None).await;
    let refusal = "pc cannot run it: its owner has not allowed timm yet";
    assert!(seen[1].starts_with(refusal) && !seen.contains(&gets.into()), "{seen:?}");
}
