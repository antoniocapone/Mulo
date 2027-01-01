//! Our owner has sent many jobs, and wants to find some of them again, or to get back the
//! space that the others take.

use std::fs;

use mulo::commands::Request;
use mulo::notes::NoteChanges;
use serde_json::json;

use crate::page::Browser;
use crate::simulation::{Job, Machine, done_so_far, wait_until};

/// It leaves a state, and its loss for each unit.
const TRAINING: Job = Job {
    run: r#"["measure", "20"]"#,
    work: "kind = \"rounds\"\nrounds = 2\nunits = 1\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"",
    limits: "cpus = 4",
    verify: "",
};

const LONG: Job = Job { run: r#"["measure", "4000"]"#, ..TRAINING };

fn keep() -> NoteChanges {
    NoteChanges { keep: true, ..NoteChanges::default() }
}

fn write(text: &str, label: &str) -> NoteChanges {
    NoteChanges { text: Some(text.into()), label: vec![label.into()], ..NoteChanges::default() }
}

#[tokio::test]
async fn a_job_is_found_again_by_its_note_even_after_a_restart() {
    let laptop = Machine::named("laptop").start().await;
    for _ in 0..2 {
        laptop.submit(TRAINING).await.unwrap();
    }
    let changes = write("a deeper network", "new data");
    let answer = laptop.command(Request::Annotate { job: 1, changes }).await.unwrap();
    assert_eq!(answer, "Job 1, job: a deeper network [new data]");

    let laptop = laptop.crash_and_start_again().await;
    let find = async |words: &str| {
        laptop.command(Request::FindJobs { words: words.into() }).await.unwrap()
    };
    let found = find("deeper new").await;
    assert!(found.contains("note: a deeper network [new data]"), "{found}");
    assert!(found.starts_with("  1  ") && !found.contains("\n  2  "), "{found}");
    assert!(find("nowhere").await.starts_with("No job has \"nowhere\""));
}

#[tokio::test]
async fn a_note_survives_when_the_job_goes_on() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(LONG);
    laptop.command(Request::Annotate { job: 1, changes: write("slow", "x") }).await.unwrap();
    laptop.command(Request::Cancel { job: 1 }).await.unwrap();
    laptop.command(Request::Resume { job: 1, on: None, units: None, follow: false }).await.unwrap();
    let again = laptop.node.jobs.find(job.number).unwrap();
    assert!(!again.has_ended());
    assert_eq!(again.note().in_words(), "slow [x]");
}

#[tokio::test]
async fn only_the_metrics_of_a_job_stay_when_its_owner_needs_the_space() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.submit(TRAINING).await.unwrap();
    let (state, metrics) = ("state/state.safetensors", "round-1/unit-0/metrics.json");
    fs::write(job.results.join("mine"), "written by our owner").unwrap();

    let clean = async |is_sure| laptop.command(Request::Clean { jobs: vec![1], is_sure }).await;
    let shown = clean(false).await.unwrap();
    assert!(shown.contains("Nothing is deleted yet"), "{shown}");
    assert!(shown.contains("mulo clean 1 --yes"), "{shown}");
    assert!(job.results.join(state).exists());

    let answer = clean(true).await.unwrap();
    assert!(answer.ends_with("are free again."), "{answer}");
    assert!(!job.results.join(state).exists());
    assert!(!job.results.join("best").exists());
    assert!(job.results.join(metrics).exists());
    assert!(job.results.join("mine").exists());
    assert_eq!(clean(true).await.unwrap(), "There is nothing to delete.");

    let laptop = laptop.crash_and_start_again().await;
    let shown = laptop.command(Request::ShowMetrics { jobs: vec![1] }).await.unwrap();
    assert!(shown.contains("loss"), "{shown}");
    let resume = Request::Resume { job: 1, on: None, units: None, follow: false };
    let advice = laptop.command(resume).await.unwrap_err();
    assert!(advice.contains("its results were deleted to free space"), "{advice}");
}

#[tokio::test]
async fn results_that_are_still_of_use_cannot_be_deleted() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(TRAINING);
    laptop.wait_for(1).await.unwrap();
    let kept = laptop.submit(TRAINING).await.unwrap();
    laptop.command(Request::Annotate { job: 2, changes: keep() }).await.unwrap();
    // The third is under way, and has what the first one has left.
    let input = "[inputs]\nold = \"OLD\"".replace("OLD", first.results.to_str().unwrap());
    let third = laptop.start_job(Job { verify: &input, ..LONG });

    let all = laptop.command(Request::Clean { jobs: vec![], is_sure: false }).await.unwrap();
    assert_eq!(all, "There is nothing to delete.");
    for (job, reason) in
        [(1, "job 3 needs them"), (2, "you want to keep them"), (3, "it is still running")]
    {
        let clean = Request::Clean { jobs: vec![job], is_sure: true };
        let error = laptop.command(clean).await.unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(laptop.node.jobs.give_up_results(job).is_err());
    }
    assert!(kept.results.join("state").exists());

    third.cancel();
    wait_until("the third to end", || third.has_ended()).await;
    laptop.command(Request::Clean { jobs: vec![1], is_sure: true }).await.unwrap();
    assert!(!first.results.join("state").exists());
    assert_eq!(done_so_far(&first), 2);
}

#[tokio::test]
async fn our_owner_searches_and_frees_space_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    for _ in 0..2 {
        laptop.submit(TRAINING).await.unwrap();
    }
    let changes = json!({"text": "deeper", "label": ["new data"], "keep": true});
    page.command(json!({"Annotate": {"job": 2, "changes": changes}})).await.unwrap();

    let jobs = &page.ask("/status?search=deeper+new").await["jobs"];
    assert_eq!([&jobs[0]["is_found"], &jobs[1]["is_found"]], [&json!(true), &json!(false)]);
    let note = json!({"text": "deeper", "labels": ["new data"], "is_kept": true});
    assert_eq!(jobs[0]["note"], note);

    let old = page.ask("/cleanable").await;
    assert_eq!(old.as_array().unwrap().len(), 1);
    assert_eq!(old[0]["number"], 1);
    assert!(old[0]["bytes"].as_u64().unwrap() > 0);
    page.command(json!({"Clean": {"jobs": [1], "is_sure": true}})).await.unwrap();
    assert_eq!(page.ask("/cleanable").await, json!([]));
    assert_eq!(page.status().await["jobs"][1]["is_cleaned"], true);
}
