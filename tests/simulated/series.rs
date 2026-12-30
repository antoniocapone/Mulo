//! Jobs that need what others make.

use std::fs;
use std::path::{Path, PathBuf};

use mulo::commands::Request;
use mulo::jobs;
use mulo::progress::End;

use crate::simulation::{Job, Machine, SimulatedNode, done_so_far, edit, wait_until};

/// Each round takes a tenth of a second.
const TRAINING: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"rounds\"\nrounds = 3\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};

/// Writes a job that goes on with this network for a tenth of a second, next to
/// another one.
pub fn write_next_to(manifest: &Path, input: &str) -> PathBuf {
    let next = manifest.with_file_name("next.toml");
    let program = "name = \"next\"\nimage = \"fake\"\ncode = \"code\"\nrun = [\"train\", \"200\"]";
    let work = "kind = \"map\"\nunits = 1";
    let text = format!("[job]\n{program}\n[inputs]\nstate = \"{input}\"\n[work]\n{work}\n");
    fs::write(&next, text).unwrap();
    next
}

/// The network that such a job has arrived at.
fn network_of(job: &jobs::Job) -> Vec<u8> {
    fs::read(job.results.join("unit-0/state.safetensors")).unwrap()
}

async fn send(laptop: &SimulatedNode, manifests: &[&PathBuf]) -> Result<String, String> {
    let manifests = manifests.iter().map(|path| path.to_path_buf()).collect();
    laptop
        .command(Request::Submit {
            manifests,
            results: None,
            on: vec![],
            units: None,
            follow: false,
        })
        .await
}

#[tokio::test]
async fn a_job_waits_for_the_one_that_makes_what_it_needs() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    let sent = send(&laptop, &[&train, &next]).await.unwrap();
    assert_eq!(sent, "job 1 has started\njob 2 has started");

    let [first, second] = [1, 2].map(|number| laptop.node.jobs.find(number).unwrap());
    wait_until("the second to wait", || second.describe() == "waiting for job 1").await;
    laptop.wait_for(1).await.unwrap();
    let is_waiting = || second.progress.report().waiting_for.is_some();
    wait_until("the second to start", || !is_waiting()).await;
    let done = laptop.wait_for(2).await.unwrap();
    let state = first.results.join("state");
    let news = format!("in/state comes from job 1: {}", state.display());
    assert_eq!(done.lines[..2], [news, "waiting for job 1, job".into()]);

    // The same job, with a common path to what is there now.
    write_next_to(&train, "results/job/state");
    let again = laptop.start_from(&next).unwrap();
    let lines = laptop.wait_for(again.number).await.unwrap().lines;
    assert!(!lines.iter().any(|line| line.contains("waiting for job")), "{lines:?}");
    assert_eq!(network_of(&second), network_of(&again));
}

#[tokio::test]
async fn whoever_trains_again_gets_the_new_network_in_the_jobs_that_come_after() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    send(&laptop, &[&train, &next]).await.unwrap();
    laptop.wait_for(2).await.unwrap();
    edit(&train, "\"200\"", "\"20\"");
    // One of them starts while the network is not there yet, and the other when it is.
    send(&laptop, &[&train, &next]).await.unwrap();
    let news = "in/state comes from job 3: ";
    assert!(laptop.wait_for(4).await.unwrap().has_shown(news));
    send(&laptop, &[&next]).await.unwrap();
    assert!(laptop.wait_for(5).await.unwrap().has_shown(news));

    let networks = [2, 4, 5].map(|job| network_of(&laptop.node.jobs.find(job).unwrap()));
    assert!(networks[0] != networks[1] && networks[1] == networks[2]);
}

#[tokio::test]
async fn a_job_does_not_start_if_the_one_that_it_needs_does_not_get_there() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(Job { run: r#"["stumble", "0"]"#, ..TRAINING });
    let next = write_next_to(&train, "job.toml/state");
    send(&laptop, &[&train, &next]).await.unwrap();
    let error = laptop.wait_for(2).await.err().unwrap();
    assert_eq!(error, "it needs the results of job 1, which has failed");
    let error = send(&laptop, &[&next]).await.unwrap_err();
    assert!(error.contains("in/state is missing: there is no "), "{error}");
    assert!(error.ends_with(" among the results of job 1, which has failed"), "{error}");

    // Once the first is right, both go on.
    edit(&train, "stumble", "train");
    laptop.command(Request::Resume { job: 1, on: None, units: None, follow: false }).await.unwrap();
    laptop.resume(2).await.unwrap();
    assert!(laptop.node.jobs.find(1).unwrap().is_done());
}

#[tokio::test]
async fn a_job_that_is_resumed_looks_for_the_last_attempt_again() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(Job { run: r#"["stumble", "0"]"#, ..TRAINING });
    let next = write_next_to(&train, "job.toml/state");
    send(&laptop, &[&train, &next]).await.unwrap();
    laptop.wait_for(2).await.err().unwrap();
    // Our owner does not go on with the first training, but starts from the beginning.
    edit(&train, "stumble", "train");
    send(&laptop, &[&train]).await.unwrap();
    assert!(laptop.resume(2).await.unwrap().has_shown("in/state comes from job 3: "));
}

#[tokio::test]
async fn a_training_can_begin_where_its_last_attempt_has_arrived() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    send(&laptop, &[&train]).await.unwrap();
    edit(&train, "[work]", "[inputs]\nstate = \"job.toml/state\"\n[work]");
    send(&laptop, &[&train]).await.unwrap();
    let second = laptop.node.jobs.find(2).unwrap();
    wait_until("the second to wait", || second.describe() == "waiting for job 1").await;
    second.cancel();
    second.progress.wait_for_the_end().await;
    // Whatever happens to it, it is not its own last attempt.
    assert!(laptop.resume(2).await.unwrap().has_shown("in/state comes from job 1: "));
}

#[tokio::test]
async fn a_training_that_was_stopped_early_can_still_be_used() {
    let laptop = Machine::named("laptop").start().await;
    // With so many rounds, it does not end before it is cancelled.
    let work = TRAINING.work.replace("rounds = 3", "rounds = 100");
    let first = laptop.start_job(Job { work: &work, ..TRAINING });
    let next = write_next_to(&first.path, "job.toml/state");
    send(&laptop, &[&next]).await.unwrap();
    wait_until("the first round", || done_so_far(&first) >= 1).await;
    first.cancel();
    let error = laptop.wait_for(2).await.err().unwrap();
    assert_eq!(error, "it needs the results of job 1, which was cancelled");
    // Now our owner knows that there will not be more.
    let done = laptop.resume(2).await.unwrap();
    assert!(done.has_shown("in/state comes from job 1, which was cancelled: "), "{:?}", done.lines);
}

#[tokio::test]
async fn a_job_that_waits_can_be_cancelled_and_goes_on_waiting_after_a_restart() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    // With so many of them, a mistake that is made now and then does not hide.
    send(&laptop, &[vec![&train], vec![&next; 8]].concat()).await.unwrap();
    let last = laptop.node.jobs.find(9).unwrap();
    wait_until("the last to wait", || last.describe() == "waiting for job 1").await;
    laptop.command(Request::Cancel { job: 9 }).await.unwrap();
    assert_eq!(last.describe(), "cancelled");

    let list = laptop.node.jobs.list();
    laptop.close().await;
    for job in &list[..8] {
        assert_eq!(job.progress.report().end, Some(End::Interrupted), "job {}", job.number);
    }
    let laptop = laptop.crash_and_start_again().await;
    let waiting = laptop.node.jobs.find(2).unwrap();
    wait_until("the second to wait again", || waiting.describe() == "waiting for job 1").await;
    for job in 1..=8 {
        laptop.wait_for(job).await.unwrap();
    }
}

#[tokio::test]
async fn results_are_found_even_if_the_node_no_longer_remembers_their_job() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    let another = Machine::named("another").start().await;
    let error = another.start_from(&next).err().unwrap().to_string();
    let advice = format!(
        "which has left no results yet: send it first, with \"mulo submit {}\"",
        train.display()
    );
    assert!(error.ends_with(&advice), "{error}");

    for steps in ["\"200\"", "\"20\"", "\"2\""] {
        edit(&train, r#""200""#, steps);
        let job = laptop.start_from(&train).unwrap();
        laptop.wait_for(job.number).await.unwrap();
        edit(&train, steps, r#""200""#);
    }
    // Our owner does not need the second any more.
    fs::remove_dir_all(train.with_file_name("results/job-2")).unwrap();
    let job = another.start_from(&next).unwrap();
    let last = train.with_file_name("results/job-3/state");
    let news = format!("in/state comes from {}: {}", train.display(), last.display());
    assert!(another.wait_for(job.number).await.unwrap().has_shown(&news));
}

#[tokio::test]
async fn an_input_that_is_nowhere_is_a_mistake_that_our_owner_hears_at_once() {
    let laptop = Machine::named("laptop").start().await;
    let three_seconds = Job { run: r#"["train", "2000"]"#, ..TRAINING };
    let train = laptop.write_manifest(three_seconds);
    laptop.start_from(&train).unwrap();
    for (input, explanation) in [
        ("jib.toml/state", "in/state comes from another job: cannot read the manifest "),
        ("results/job/state", "in/state is not there yet: job 1 is still making it"),
        ("results/job/state", "/job.toml/state\" in the manifest"),
    ] {
        let error = send(&laptop, &[&write_next_to(&train, input)]).await.unwrap_err();
        assert!(error.contains(explanation), "{error}");
    }
    laptop.wait_for(1).await.unwrap();
    let error = send(&laptop, &[&write_next_to(&train, "job.toml/best")]).await.unwrap_err();
    assert!(error.ends_with("results/job/best among the results of job 1"), "{error}");
    assert_eq!(laptop.node.jobs.list().len(), 1);
}

#[tokio::test]
async fn of_several_jobs_none_starts_if_there_is_a_mistake_in_one() {
    let laptop = Machine::named("laptop").start().await;
    let train = laptop.write_manifest(TRAINING);
    let next = write_next_to(&train, "job.toml/state");
    edit(&next, "units = 1", "units = 0");
    let error = send(&laptop, &[&train, &next]).await.unwrap_err();
    assert!(error.contains("\"units\" must be between 1 and"), "{error}");
    assert!(laptop.node.jobs.list().is_empty());

    let (manifests, results) =
        (vec![train.clone(), train.clone()], Some(train.with_file_name("a")));
    let request = Request::Submit { manifests, results, on: vec![], units: None, follow: false };
    let error = laptop.command(request).await.unwrap_err();
    assert!(error.contains("each job needs a folder of its own"), "{error}");
}

#[tokio::test]
async fn whoever_sends_several_jobs_hears_how_all_of_them_go() {
    let laptop = Machine::named("laptop").start().await;
    let three_seconds = Job { run: r#"["train", "2000"]"#, ..TRAINING };
    let train = laptop.write_manifest(three_seconds);
    let next = write_next_to(&train, "job.toml/state");
    let request = Request::Submit {
        manifests: vec![train, next],
        results: None,
        on: vec![],
        units: None,
        follow: true,
    };
    let shown = laptop.command(request).await.unwrap();
    let places = ["job 1 goes on even if", "round 2 is done", "job 2 goes on even if", "unit 0 on"]
        .map(|text| shown.rfind(text).unwrap_or_else(|| panic!("no {text:?} in {shown}")));
    assert!(places.is_sorted(), "{shown}");
    // The time that the second has waited is not its own.
    let times = shown.lines().filter_map(|line| line.strip_prefix("done in ")?.split(' ').next());
    let [first, second] = times.map(|time| time.parse().unwrap()).collect::<Vec<u32>>()[..] else {
        panic!("{shown}")
    };
    assert!(first >= 3 && second < 3, "{shown}");
}
