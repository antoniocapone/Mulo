//! What happens when an owner chooses whether to split a training, and into how many
//! units.

use std::path::Path;
use std::sync::Arc;

use mulo::commands::Request;
use mulo::job::Manifest;
use mulo::jobs;

use crate::simulation::{Job, Machine, SimulatedNode, done_so_far, introduce, wait_until};

/// Each round takes a twentieth of a second.
const TRAINING: Job = Job {
    run: r#"["train", "100"]"#,
    work: "kind = \"rounds\"\nrounds = 4\nunits = 2\nstate = \"state.safetensors\"",
    limits: "cpus = 1",
    verify: "",
};
const INDEPENDENT: Job = Job { work: "kind = \"map\"\nunits = 2", ..TRAINING };

/// Sends a job that is already on the disk, split into this many units.
async fn send(
    laptop: &SimulatedNode,
    manifest: &Path,
    units: Option<u32>,
) -> Result<Arc<jobs::Job>, String> {
    let manifests = vec![manifest.to_owned()];
    let request =
        Request::Submit { manifests, results: None, on: Vec::new(), units, follow: false };
    laptop.command(request).await?;
    Ok(laptop.node.jobs.list().pop().unwrap())
}

/// How many units each round of a job has had so far.
fn units_of_rounds(job: &jobs::Job) -> Vec<usize> {
    job.progress.report().rounds.iter().map(Vec::len).collect()
}

#[tokio::test]
async fn the_same_training_can_be_whole_or_split() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    for (chosen, units) in [(None, 2), (Some(1), 1), (Some(3), 3)] {
        let job = send(&laptop, &manifest, chosen).await.unwrap();
        laptop.wait_for(job.number).await.unwrap();
        assert_eq!(units_of_rounds(&job), [units; 4], "{chosen:?}");
        // Whoever submits its recipe does the same again.
        let name = job.results.file_name().unwrap().to_str().unwrap();
        let recipe = job.results.with_file_name(format!("{name}.recipe/job.toml"));
        assert_eq!(Manifest::read(&recipe).unwrap().units_per_round() as usize, units);
    }
}

/// Whoever splits a training wants more machines to work on it.
#[tokio::test]
async fn the_units_of_a_round_go_to_different_machines() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine { kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&laptop, &pc).await;

    // Each of them has room for all units.
    let work = TRAINING.work.replace("rounds = 4", "rounds = 10");
    let job = laptop.start_job(Job { work: &work, ..TRAINING });
    laptop.wait_for(job.number).await.unwrap();
    let rounds = &job.progress.report().rounds;
    let split = rounds.iter().filter(|units| units[0] != units[1]).count();
    // Now and then a machine may answer too late, if the computer that runs the tests
    // is slow.
    assert!(split > 5, "{split} rounds of 10 have run on two machines");
}

#[tokio::test]
async fn a_training_that_goes_on_keeps_the_choice_of_its_owner() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    let job = send(&laptop, &manifest, Some(1)).await.unwrap();
    wait_until("the first round", || done_so_far(&job) >= 1).await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    job.cancel();
    job.progress.wait_for_the_end().await;
    laptop.resume(job.number).await.unwrap();
    let job = laptop.node.jobs.find(job.number).unwrap();
    assert_eq!(units_of_rounds(&job), [1; 4], "the manifest still says two");
}

#[tokio::test]
async fn whoever_resumes_a_training_can_split_the_rest_in_another_way() {
    let laptop = Machine::named("laptop").start().await;
    let long = TRAINING.work.replace("rounds = 4", "rounds = 40");
    let manifest = laptop.write_manifest(Job { work: &long, ..TRAINING });
    let job = send(&laptop, &manifest, Some(1)).await.unwrap();
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    job.cancel();
    job.progress.wait_for_the_end().await;

    let units = Some(3);
    let request = Request::Resume { job: job.number, on: None, units, follow: false };
    laptop.command(request).await.unwrap();
    laptop.wait_for(job.number).await.unwrap();
    let units = units_of_rounds(&laptop.node.jobs.find(job.number).unwrap());
    let (whole, split) = units.split_at(units.iter().take_while(|units| **units == 1).count());
    assert!(!whole.is_empty() && !split.is_empty(), "{units:?}");
    assert!(split.iter().all(|units| *units == 3), "{units:?}");
}

/// Its script may need exactly as many as its author has written.
#[tokio::test]
async fn units_that_do_not_depend_on_each_other_are_not_split_in_another_way() {
    let laptop = Machine::named("laptop").start().await;
    let manifests = [TRAINING, INDEPENDENT].map(|job| laptop.write_manifest(job)).to_vec();
    let request =
        Request::Submit { manifests, results: None, on: vec![], units: Some(1), follow: false };
    let error = laptop.command(request).await.unwrap_err();
    assert!(error.contains("only a job with rounds can be split"), "{error}");
    assert!(laptop.node.jobs.list().is_empty(), "not even the first of them has started");
}
