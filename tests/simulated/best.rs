//! The best round of a training, whose state no later round replaces.

use std::fs;
use std::path::Path;

use mulo::commands::Request;
use mulo::metrics::{self, Value};
use mulo::runner::fake::STATE;
use serde_json::json;

use crate::page::Browser;
use crate::simulation::{FinishedJob, Job, Machine, done_so_far, edit, wait_until};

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
    wait_until("round 3 to be done too", || done_so_far(&job) >= 4).await;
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

/// TRAINING with this many rounds, which ends once some in a row are no better.
fn patient_work(rounds: u32, patience: u32) -> String {
    let work = TRAINING.work.replace("rounds = 5", &format!("rounds = {rounds}"));
    format!("{work}\npatience = {patience}")
}

#[tokio::test]
async fn a_training_that_no_longer_improves_ends_early() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { work: &patient_work(20, 2), ..TRAINING });
    let finished = laptop.wait_for(job.number).await.unwrap();
    // Round 1 was not better, but round 2 was, and with it the count starts again.
    let reason = "the last 2 rounds were no better than round 2, so the training ends here, after \
                  5 of 20 rounds. To go on all the same, run \"mulo resume 1\"";
    assert!(finished.has_shown(reason), "{:?}", finished.lines);
    for (round, best) in [(1, 0), (3, 2)] {
        let warning =
            format!("but round {best} was better: 1 more like this and the training ends");
        let is_warning = |line: &&String| line.starts_with(&format!("round {round} is done"));
        let line = finished.lines.iter().find(is_warning).unwrap();
        assert!(line.ends_with(&warning), "{line}");
    }
    assert_eq!(finished.times_shown("1 more like this"), 2);
    assert_eq!(job.describe(), "done after 5 of 20 rounds");

    // Everything is as if it had only these rounds to do.
    let shorter = laptop.start_job(TRAINING);
    laptop.wait_for(shorter.number).await.unwrap();
    for folder in ["state", "best"] {
        assert_eq!(state_in(&job.results, folder), state_in(&shorter.results, folder));
    }
    assert_eq!(shorter.describe(), "done");

    let page = Browser::open(&laptop).await;
    // The last one comes first.
    let jobs = &page.status().await["jobs"];
    assert_eq!((&jobs[0]["ended_early"], &jobs[1]["ended_early"]), (&json!(false), &json!(true)));
}

#[tokio::test]
async fn nobody_is_warned_of_an_early_end_that_cannot_come() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.submit(Job { work: &patient_work(5, 4), ..TRAINING }).await.unwrap();
    assert!(!job.has_shown("more like this"), "{:?}", job.lines);
}

#[tokio::test]
async fn a_training_that_ended_early_can_go_on() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { work: &patient_work(20, 2), ..TRAINING });
    laptop.wait_for(job.number).await.unwrap();
    // It is as patient as it was at the beginning, although the best is long ago.
    let again = laptop.resume(job.number).await.unwrap();
    assert!(again.has_shown("going on: 5 of 20 rounds done"), "{:?}", again.lines);
    let done = done_so_far(&laptop.node.jobs.find(job.number).unwrap());
    assert!(done >= 7 && again.units_started_on("laptop") == 2 * (done - 5), "{:?}", again.lines);

    // Even if its node stops in the meantime.
    let other = laptop.start_job(Job { work: &patient_work(20, 2), ..TRAINING });
    laptop.wait_for(other.number).await.unwrap();
    let other = laptop.start_again(other.number).unwrap();
    wait_until("one more round to be done", || done_so_far(&other) >= 6).await;
    let laptop = laptop.crash_and_start_again().await;
    laptop.wait_for(other.number).await.unwrap();
    assert_eq!(done_so_far(&laptop.node.jobs.find(other.number).unwrap()), done);
}

#[tokio::test]
async fn a_loss_that_is_not_a_number_stops_the_training_at_once() {
    let laptop = Machine::named("laptop").start().await;
    let work = patient_work(6, 5);
    let job = laptop.start_job(Job { run: r#"["diverge", "3"]"#, work: &work, ..TRAINING });
    let error = laptop.wait_for(job.number).await.err().unwrap();
    assert!(error.contains("the loss of round 3 is NaN"), "{error}");
    let left = job.results.join("round-3");
    assert!(error.contains(&format!("what it has left is in {}", left.display())) && left.exists());

    // That round does not count, and the network of the one before is still there.
    assert_eq!(done_so_far(&job), 3);
    let work = TRAINING.work.replace("rounds = 5", "rounds = 3");
    let good = Job { run: r#"["diverge", "9"]"#, work: &work, ..TRAINING };
    let good = laptop.submit(good).await.unwrap();
    for folder in ["state", "best"] {
        assert_eq!(state_in(&job.results, folder), state_in(&good.results, folder));
    }
    edit(&job.path, r#""diverge", "3""#, r#""diverge", "9""#);
    let again = laptop.resume(job.number).await.unwrap();
    assert!(again.has_shown("going on: 3 of 6 rounds done"), "{:?}", again.lines);
}

#[tokio::test]
async fn without_patience_a_training_goes_on_even_if_it_has_gone_wrong() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(Job { run: r#"["diverge", "3"]"#, ..TRAINING });
    let finished = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(done_so_far(&job), 5);
    assert_eq!(finished.times_shown("cannot be the best, because its loss is NaN"), 2);
    assert!(job.progress.report().best.as_ref().is_some_and(|best| best.round < 3));
}

#[tokio::test]
async fn patience_ends_with_an_error_if_no_round_has_the_number_that_matters() {
    let laptop = Machine::named("laptop").start().await;
    let work = patient_work(20, 3).replace("lowest loss", "highest accuracy");
    let job = laptop.start_job(Job { work: &work, ..TRAINING });
    let error = laptop.wait_for(job.number).await.err().unwrap();
    let reason = "after 3 rounds there still is no number called \"accuracy\" among the metrics";
    assert!(error.contains(reason), "{error}");
    // The rounds themselves are as good as any other.
    edit(&job.path, "highest accuracy", "lowest loss");
    let again = laptop.resume(job.number).await.unwrap();
    assert!(again.has_shown("going on: 3 of 20 rounds done"), "{:?}", again.lines);
}
