//! What an owner can still do with a job that has ended.

use std::fs;
use std::path::Path;

use mulo::commands::{Request, answer};
use mulo::progress::End;

use crate::simulation::{Job, Machine, wait_until};

/// The units run one at a time, for a tenth of a second each.
const UNITS: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 4",
    verify: "",
};

/// Changes a file, as an owner does with an editor.
fn edit(file: &Path, before: &str, after: &str) {
    let text = fs::read_to_string(file).unwrap();
    assert!(text.contains(before), "{text}");
    fs::write(file, text.replace(before, after)).unwrap();
}

#[tokio::test]
async fn a_job_that_failed_goes_on_once_its_mistake_is_corrected() {
    let laptop = Machine::named("laptop").start().await;
    // It is the last unit, so all the others are done by the time it fails.
    let job = laptop.start_job(Job { run: r#"["stumble", "5"]"#, ..UNITS });
    let error = laptop.wait_for(job.number).await.err().unwrap();
    assert!(error.contains("unit 5 failed again"), "{error}");

    edit(&job.path, "stumble", "infer");
    let job = laptop.resume(job.number).await.unwrap();
    assert!(job.has_shown("going on: 5 of 6 units done"), "{:?}", job.lines);
    assert_eq!(job.units_started_on("laptop"), 1);
    for unit in 0..6 {
        assert!(job.results.join(format!("unit-{unit}/answers.json")).exists());
    }
}

#[tokio::test]
async fn a_training_that_is_done_can_do_more_rounds() {
    let laptop = Machine::named("laptop").start().await;
    let training =
        |rounds| format!("kind = \"rounds\"\n{rounds}\nunits = 2\nstate = \"state.safetensors\"");
    let in_one_go = laptop.submit(Job { work: &training("rounds = 4"), ..UNITS }).await.unwrap();
    let job = laptop.start_job(Job { work: &training("rounds = 2"), ..UNITS });
    laptop.wait_for(job.number).await.unwrap();
    let error = laptop.resume(job.number).await.err().unwrap();
    assert!(error.contains("nothing is left to do after 2 rounds"), "{error}");

    edit(&job.path, "rounds = 2", "rounds = 4");
    let job = laptop.resume(job.number).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 4);
    let final_state = |results: &Path| fs::read(results.join("state/state.safetensors")).unwrap();
    assert_eq!(final_state(&job.results), final_state(&in_one_go.results));
}

#[tokio::test]
async fn a_cancelled_job_goes_on_when_its_owner_wants_even_after_a_restart() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("the first result", || job.describe() == "1 of 6 units done").await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.resume(job.number).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 5);
}

#[tokio::test]
async fn results_that_were_deleted_are_computed_again() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    laptop.wait_for(job.number).await.unwrap();
    fs::remove_dir_all(job.results.join("unit-4")).unwrap();
    let job = laptop.resume(job.number).await.unwrap();
    assert_eq!(
        (job.units_started_on("laptop"), job.times_shown("unit 4 on laptop: started")),
        (1, 1)
    );
    assert!(job.results.join("unit-4/state.safetensors").exists());
}

#[tokio::test]
async fn a_job_that_is_running_cannot_be_resumed() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    let request = || Request::Resume { job: job.number, on: None, follow: false };
    let resume = || answer(&laptop.node, request());
    assert!(resume().await.unwrap_err().to_string().contains("job 1 is still running"));
    job.cancel();
    job.progress.wait_for_the_end().await;
    let (one, other) = tokio::join!(resume(), resume());
    assert!(one.is_ok() != other.is_ok(), "only one of them can go on with it");
}

/// Whoever wants to start from the beginning may well delete the folder first.
#[tokio::test]
async fn a_job_that_is_running_keeps_its_folder_even_if_someone_deletes_it() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(UNITS);
    wait_until("the first result", || job.describe() == "1 of 6 units done").await;
    fs::remove_dir_all(&job.results).unwrap();
    let error = laptop.start_from(&job.path).err().unwrap().to_string();
    assert!(error.contains("job 1 is still running"), "{error}");
    assert!(error.contains("run \"mulo cancel 1\""), "{error}");

    job.cancel();
    job.progress.wait_for_the_end().await;
    let _ = fs::remove_dir_all(&job.results);
    laptop.start_from(&job.path).unwrap();
}

#[tokio::test]
async fn two_jobs_never_put_their_results_in_the_same_folder() {
    let laptop = Machine::named("laptop").start().await;
    let failed = laptop.start_job(Job { run: r#"["nonsense"]"#, ..UNITS });
    laptop.wait_for(failed.number).await.err().unwrap();
    edit(&failed.path, "nonsense", "infer");
    // The first job has left no folder behind, so the second one can take it.
    let job = laptop.start_from(&failed.path).unwrap();
    laptop.wait_for(job.number).await.unwrap();

    let error = laptop.resume(failed.number).await.err().unwrap();
    assert!(error.contains("now has the results of job 2"), "{error}");
    let error = laptop.start_from(&failed.path).err().unwrap().to_string();
    assert!(error.contains("run \"mulo resume 2\""), "{error}");
}
