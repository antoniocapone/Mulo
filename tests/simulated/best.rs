//! The best round of a training, whose state no later round replaces.

use std::fs;
use std::path::Path;

use mulo::commands::Request;
use mulo::metrics::{self, Value};
use mulo::runner::fake::STATE;

use crate::simulation::{FinishedJob, Job, Machine, edit, wait_until};

/// It learns all that it can in the first round. From there on, each round is a
/// little better or a little worse than the one before: the best is number 2.
const TRAINING: Job = Job {
    run: r#"["measure", "300"]"#,
    work: "kind = \"rounds\"\nrounds = 5\nunits = 2\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"",
    limits: "cpus = 4",
    verify: "",
};

fn state_in(results: &Path, folder: &str) -> Vec<u8> {
    fs::read(results.join(folder).join(STATE)).unwrap()
}

/// What a job says of its best round, each time that there is a new one and at
/// the end.
fn news_of(job: &FinishedJob) -> Vec<&str> {
    let about_the_best = job.lines.iter().filter(|line| line.contains(" best "));
    about_the_best.map(|line| line.split([',', ':']).next().unwrap()).collect()
}

#[tokio::test]
async fn the_state_of_the_best_round_stays_when_later_rounds_are_worse() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    let finished = laptop.wait_for(job.number).await.unwrap();
    let loss_in = |round| metrics::average(&job, round, "loss").unwrap();
    assert!([0, 1, 3, 4].into_iter().all(|other| loss_in(2) < loss_in(other)));

    let short = Value::Number(loss_in(2));
    let place = job.results.join("best");
    let last_words = format!("round 2, whose loss is {short}: its state is in {}", place.display());
    assert!(finished.has_shown(&format!("the best is {last_words}")), "{:?}", finished.lines);
    assert_eq!(news_of(&finished), ["round 0 is done", "round 2 is done", "the best is round 2"]);
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(shown.contains(&format!("best: round 2, whose loss is {short}")), "{shown}");

    // A training that ends with that round leaves the same state.
    let shorter = TRAINING.work.replace("rounds = 5", "rounds = 3");
    let shorter = laptop.submit(Job { work: &shorter, ..TRAINING }).await.unwrap();
    assert_eq!(state_in(&job.results, "best"), state_in(&shorter.results, "state"));
    assert_ne!(state_in(&job.results, "best"), state_in(&job.results, "state"));
}

#[tokio::test]
async fn a_node_that_stops_does_not_forget_the_best_round() {
    let laptop = Machine::named("laptop").start().await;
    let in_one_go = laptop.submit(TRAINING).await.unwrap();
    let job = laptop.start_job(TRAINING);
    wait_until("round 3 to be done too", || job.describe() == "4 of 5 rounds done").await;
    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(news_of(&job), ["the best is round 2"]);
    assert_eq!(state_in(&job.results, "best"), state_in(&in_one_go.results, "best"));
}

#[tokio::test]
async fn a_training_that_goes_on_can_begin_to_look_for_its_best_round() {
    let laptop = Machine::named("laptop").start().await;
    let work = TRAINING.work.replace("best = \"lowest loss\"", "").replace("= 5", "= 3");
    let job = laptop.start_job(Job { work: &work, ..TRAINING });
    laptop.wait_for(job.number).await.unwrap();
    assert!(!job.results.join("best").exists());

    // The states of the rounds before the last one are gone.
    edit(&job.path, "rounds = 3", "best = \"lowest loss\"\nrounds = 4");
    let again = laptop.resume(job.number).await.unwrap();
    assert_eq!(news_of(&again), ["round 2 was done", "the best is round 2"]);
}

#[tokio::test]
async fn the_search_starts_over_if_the_best_state_is_deleted_or_something_else_matters() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    laptop.wait_for(job.number).await.unwrap();
    fs::remove_dir_all(job.results.join("best")).unwrap();
    edit(&job.path, "rounds = 5", "rounds = 6");
    let again = laptop.resume(job.number).await.unwrap();
    assert_eq!(news_of(&again), ["round 4 was done", "round 5 is done", "the best is round 5"]);

    edit(&job.path, "rounds = 6", "rounds = 7");
    edit(&job.path, "lowest loss", "highest loss");
    let again = laptop.resume(job.number).await.unwrap();
    assert_eq!(news_of(&again), ["round 5 was done", "round 6 is done", "the best is round 6"]);
}

#[tokio::test]
async fn a_training_is_done_even_if_no_metric_has_the_right_name() {
    let laptop = Machine::named("laptop").start().await;
    let work = TRAINING.work.replace("lowest loss", "highest accuracy");
    let job = laptop.submit(Job { work: &work, ..TRAINING }).await.unwrap();
    let reason = "but it cannot be the best, because unit 0 has left no number called \
                  \"accuracy\": its metrics are loss 0.";
    assert_eq!(job.times_shown(reason), 5, "{:?}", job.lines);
    assert!(!job.has_shown("the best is") && !job.results.join("best").exists());
}
