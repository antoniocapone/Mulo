//! What our owner can still read of what a job has said.

use std::fs;

use mulo::commands::Request;
use mulo::progress::End;

use crate::simulation::{Job, Machine, wait_until};

/// Each round takes a fifth of a second.
const TRAINING: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"rounds\"\nrounds = 4\nunits = 2\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};

const NONSENSE: Job = Job { run: r#"["nonsense", "9"]"#, ..TRAINING };

/// The lines of a log, without the times.
fn read(log: &str) -> Vec<String> {
    let text = fs::read_to_string(log).unwrap();
    text.lines().map(|line| line[21..].to_owned()).collect()
}

#[tokio::test]
async fn all_that_a_job_says_stays_next_to_its_results_whatever_happens_to_the_node() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    wait_until("two rounds", || job.describe() == "2 of 4 rounds done").await;
    let laptop = laptop.crash_and_start_again().await;
    let last_part = laptop.wait_for(job.number).await.unwrap().lines;

    let log = read(&format!("{}.log", job.results.display()));
    let title = format!("--- job 1, from {}", job.path.display());
    let titles: Vec<usize> = (0..log.len()).filter(|line| log[*line] == title).collect();
    let [0, again] = titles[..] else { panic!("{log:#?}") };
    let rounds = |lines: &[String]| {
        let ends = lines.iter().filter(|line| line.contains(" is done, "));
        ends.map(|line| line[..7].to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(rounds(&log[..again]), ["round 0", "round 1"]);
    assert_eq!(rounds(&log[again..]), ["round 2", "round 3"]);
    assert_eq!(log[again + 1..log.len() - 1], last_part);
    assert_eq!(log.last().unwrap(), "--- done");
}

#[tokio::test]
async fn a_job_that_fails_at_once_leaves_only_its_log_where_the_next_attempt_goes_on() {
    let laptop = Machine::named("laptop").start().await;
    let failed = laptop.start_job(NONSENSE);
    let reason = laptop.wait_for(failed.number).await.err().unwrap();
    assert!(!failed.results.exists());
    let log = format!("{}.log", failed.results.display());
    assert_eq!(read(&log).last().unwrap(), &format!("--- failed: {reason}"));
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(shown.contains(&log), "{shown}");

    let text = fs::read_to_string(&failed.path).unwrap();
    fs::write(&failed.path, text.replace("nonsense", "train")).unwrap();
    let job = laptop.start_from(&failed.path).unwrap();
    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.results, failed.results);
    let log = read(&log);
    assert!(log.contains(&format!("--- job 2, from {}", job.path.display())), "{log:#?}");
    assert!(log.contains(&format!("--- failed: {reason}")), "{log:#?}");
}

#[tokio::test]
async fn a_job_does_not_need_its_log_to_work() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    fs::create_dir_all(manifest.with_file_name("results").join("job.log")).unwrap();
    let job = laptop.start_from(&manifest).unwrap().number;
    let job = laptop.wait_for(job).await.unwrap();
    assert_eq!(job.times_shown("cannot write down what this job says"), 1, "{:?}", job.lines);
}

#[tokio::test]
async fn a_log_says_how_a_job_was_stopped_and_that_it_went_on() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(TRAINING);
    wait_until("the first round", || job.describe() == "1 of 4 rounds done").await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
    laptop.resume(job.number).await.unwrap();
    let log = read(&format!("{}.log", job.results.display()));
    let marks: Vec<&String> = log.iter().filter(|line| line.starts_with("---")).collect();
    let title = &format!("--- job 1, from {}", job.path.display());
    assert_eq!(marks, [title, "--- cancelled", title, "--- done"]);
}
