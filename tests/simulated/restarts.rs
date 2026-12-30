//! What becomes of a job when its node stops, and starts again.

use std::fs;
use std::path::Path;
use std::time::Duration;

use mulo::jobs;
use mulo::progress::End;
use tokio::time::sleep;

use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, has_said, introduce, next_end, wait_until,
};

/// The units run one at a time, for a tenth of a second each.
const UNITS: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 4",
    verify: "",
};

const TRAINING: Job = Job {
    work: "kind = \"rounds\"\nrounds = 4\nunits = 2\nstate = \"state.safetensors\"",
    ..UNITS
};

fn final_state(results: &Path) -> Vec<u8> {
    fs::read(results.join("state/state.safetensors")).unwrap()
}

#[tokio::test]
async fn a_training_goes_on_from_the_last_round_and_ends_as_if_nothing_had_happened() {
    let laptop = Machine::named("laptop").start().await;
    let undisturbed = laptop.submit(TRAINING).await.unwrap();
    let job = laptop.start_job(TRAINING);
    wait_until("two rounds", || done_so_far(&job) >= 2).await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.done_before() >= 2, "{:?}", job.lines);
    assert_eq!(job.units_started_on("laptop"), 2 * (4 - job.done_before()));
    assert_eq!(final_state(&job.results), final_state(&undisturbed.results));
}

#[tokio::test]
async fn units_that_were_done_are_not_done_again() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("two results", || done_so_far(&job) >= 2).await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.done_before() >= 2, "{:?}", job.lines);
    assert_eq!(job.units_started_on("laptop"), 6 - job.done_before());
    for unit in 0..6 {
        assert!(job.results.join(format!("unit-{unit}/state.safetensors")).exists());
    }
}

#[tokio::test]
async fn a_job_goes_on_as_it_was_sent_whatever_happens_to_its_files() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    fs::remove_dir_all(job.path.parent().unwrap().join("code")).unwrap();
    fs::write(&job.path, "this is no longer a manifest").unwrap();

    let laptop = laptop.crash_and_start_again().await;
    laptop.wait_for(job.number).await.unwrap();
}

/// Changes a bit in all the files that a machine keeps for jobs, as an old disk may
/// do. They are still as long as they should be.
fn damage_the_store_of(machine: &SimulatedNode) {
    for file in fs::read_dir(machine.node.folder.join("files")).unwrap() {
        let path = file.unwrap().path();
        let mut content = fs::read(&path).unwrap();
        *content.last_mut().unwrap() ^= 1;
        fs::remove_file(&path).unwrap();
        fs::write(&path, content).unwrap();
    }
}

#[tokio::test]
async fn a_job_does_not_go_on_with_files_that_were_damaged_in_the_meantime() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    damage_the_store_of(&laptop);

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("reading them again"), "{:?}", job.lines);
}

/// The second job needs the same files as the first, and gives the same results. So
/// both machines seem to have everything already.
#[tokio::test]
async fn what_an_old_disk_has_damaged_is_not_used_for_the_next_job() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let first = laptop.start_job_on(&["pc"], TRAINING).await;
    let first = laptop.wait_for(first.number).await.unwrap();

    damage_the_store_of(&laptop);
    damage_the_store_of(&pc);
    let laptop = laptop.crash_and_start_again().await;
    let pc = pc.crash_and_start_again().await;
    introduce(&laptop, &pc).await;
    let second = laptop.start_job_on(&["pc"], TRAINING).await;
    let second = laptop.wait_for(second.number).await.unwrap();
    assert_eq!(second.units_started_on("pc"), 8, "{:?}", second.lines);
    assert_eq!(final_state(&second.results), final_state(&first.results));
}

#[tokio::test]
async fn closing_the_node_only_interrupts_its_jobs() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    laptop.node.jobs.stop_everything().await;
    assert_eq!(job.progress.wait_for_the_end().await, End::Interrupted);
    assert!(job.results.exists(), "nobody else may take its folder in the meantime");

    let laptop = laptop.crash_and_start_again().await;
    laptop.wait_for(job.number).await.unwrap();
}

/// Otherwise the node would believe that its owner is still looking, and would
/// not tell them how it ended.
#[tokio::test]
async fn a_job_that_goes_on_after_a_restart_was_not_sent_just_now() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("the first result", || done_so_far(&job) >= 1).await;

    let laptop = laptop.crash_and_start_again().await;
    let mut ended = laptop.node.jobs.ended.subscribe();
    assert_eq!(next_end(&mut ended).await.sent_at, None);
    // But this is something that its owner does.
    laptop.resume(job.number).await.unwrap();
    assert!(next_end(&mut ended).await.sent_at.is_some());
}

#[tokio::test]
async fn a_job_that_has_ended_is_still_there_but_does_not_start_again() {
    let laptop = Machine::named("laptop").start().await;
    let done = laptop.submit(TRAINING).await.unwrap();
    let cancelled = laptop.start_job(UNITS);
    wait_until("the first result", || done_so_far(&cancelled) >= 1).await;
    cancelled.cancel();
    cancelled.progress.wait_for_the_end().await;

    let laptop = laptop.crash_and_start_again().await;
    laptop.submit(UNITS).await.unwrap();
    let jobs = laptop.node.jobs.list();
    let ends: Vec<String> = jobs.iter().map(|job| job.describe()).collect();
    assert_eq!(ends, ["done", "cancelled", "done"]);
    assert_eq!((&jobs[0].results, jobs[0].progress.report().rounds.len()), (&done.results, 4));
    let last_words =
        |job: &jobs::Job| -> Vec<String> { job.progress.report().lines.iter().cloned().collect() };
    assert_eq!(last_words(&jobs[0]), done.lines);
    assert_eq!(last_words(&jobs[1]), last_words(&cancelled));
}

/// Without a moment of patience, the machine that sent the job would do by
/// itself what the other one does much faster.
#[tokio::test]
async fn a_node_that_starts_again_waits_for_the_faster_machine() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { speed: 4000.0, ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;
    let many_rounds = TRAINING.work.replace("rounds = 4", "rounds = 100");
    let job = laptop.start_job(Job { work: &many_rounds, ..TRAINING });
    wait_until("the first round", || done_so_far(&job) >= 1).await;

    let pc = pc.fall_asleep();
    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    let is_waiting = || has_said(&job, "giving pc 30 seconds to arrive");
    wait_until("the laptop to wait", is_waiting).await;
    sleep(Duration::from_millis(300)).await;
    assert!(!has_said(&job, "started"), "the laptop has begun by itself");

    let pc = pc.wake_up().await;
    introduce(&laptop, &pc).await;
    // Long before those 30 seconds are over.
    wait_until("the job to go on", || has_said(&job, "started")).await;
}
