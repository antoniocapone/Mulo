//! Trainings that their owner puts before the others.

use std::sync::Arc;

use mulo::commands::{Request, Submission};
use mulo::jobs;
use serde_json::json;

use crate::page::Browser;
use crate::series::write_next_to;
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, has_said, introduce, wait_until,
};

/// Each round takes a tenth of a second on a common machine, and all of it.
const SHORT: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"rounds\"\nrounds = 3\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};
/// Half a second for each round.
const LONG: Job = Job {
    run: r#"["train", "1000"]"#,
    work: "kind = \"rounds\"\nrounds = 8\nunits = 1\nstate = \"state.safetensors\"",
    ..SHORT
};
/// Its first round never ends.
const ENDLESS: Job = Job { run: r#"["train", "100000000"]"#, ..SHORT };

/// Sends a job that comes before all others.
async fn send_first(laptop: &SimulatedNode, job: Job<'_>) -> Arc<jobs::Job> {
    let manifests = vec![laptop.write_manifest(job)];
    let submission = Submission { manifests, first: true, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await.unwrap();
    laptop.node.jobs.list().pop().unwrap()
}

async fn put_first(laptop: &SimulatedNode, job: &jobs::Job) -> Result<String, String> {
    laptop.command(Request::PutFirst { job: job.number }).await
}

fn rounds_started(job: &jobs::Job) -> usize {
    job.progress.report().lines.iter().filter(|line| line.contains(": started")).count()
}

async fn wait_for_the_first_round(job: &jobs::Job) {
    wait_until("the first round to start", || rounds_started(job) == 1).await;
}

fn waits_for(job: &jobs::Job, first: &jobs::Job) -> bool {
    has_said(job, &format!("waiting for job {}, which comes first on laptop", first.number))
}

#[tokio::test]
async fn a_job_that_comes_first_starts_when_the_running_round_ends() {
    let laptop = Machine::named("laptop").start().await;
    let long = laptop.start_job(LONG);
    let next = laptop.start_job(SHORT);
    wait_until("the next one to wait", || waits_for(&next, &long)).await;

    let urgent = send_first(&laptop, SHORT).await;
    wait_until("the urgent one to start", || has_said(&urgent, "on laptop: started")).await;
    let only_a_round = "waiting for the round of job 1 that is running on laptop";
    assert!(has_said(&urgent, only_a_round), "{:?}", urgent.progress.report().lines);
    let rounds = done_so_far(&long);
    assert!((1..8).contains(&rounds), "{rounds} rounds");
    assert_eq!(rounds_started(&long), rounds, "one of them was interrupted, or is running");

    laptop.wait_for(urgent.number).await.unwrap();
    laptop.wait_for(next.number).await.unwrap();
    assert!(long.is_done(), "the others go on in the same order as before");
}

#[tokio::test]
async fn the_job_that_gave_way_goes_on_from_its_last_round() {
    let laptop = Machine::named("laptop").start().await;
    let long = laptop.start_job(LONG);
    let urgent = laptop.start_job(SHORT);
    wait_until("the short one to wait", || waits_for(&urgent, &long)).await;
    let answer = put_first(&laptop, &urgent).await.unwrap();
    assert_eq!(
        answer,
        "Job 2 comes before your other jobs from now on. A round that is running is not \
         interrupted."
    );
    laptop.wait_for(urgent.number).await.unwrap();
    assert!(waits_for(&long, &urgent), "{:?}", long.progress.report().lines);
    assert!(!long.is_done());
    laptop.wait_for(long.number).await.unwrap();
    assert_eq!(rounds_started(&long), 8, "{:?}", long.progress.report().lines);
}

#[tokio::test]
async fn whoever_gives_way_goes_elsewhere_if_it_ends_much_earlier_there() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    // A second for each round on the pc, and twenty on the laptop.
    let long = laptop.start_job(Job { run: r#"["train", "40000"]"#, ..LONG });
    wait_until("it to start on the pc", || has_said(&long, "on pc: started")).await;
    let endless = send_first(&laptop, ENDLESS).await;
    wait_until("the urgent one to start", || has_said(&endless, "on pc: started")).await;
    // Nobody knows how long the other one takes, so it counts as much as this one.
    wait_until("the long one to wait", || {
        has_said(&long, &format!("waiting for job {}, which comes first on pc", endless.number))
    })
    .await;

    let tablet = Machine { kind: "tablet", ..Machine::fast("tablet") }.start().await;
    introduce(&laptop, &tablet).await;
    wait_until("it to go on there", || has_said(&long, "on tablet: started")).await;
    assert_eq!(rounds_started(&long), done_so_far(&long) + 1);
}

#[tokio::test]
async fn the_order_survives_a_restart() {
    let laptop = Machine::named("laptop").start().await;
    let jobs = [ENDLESS, SHORT, SHORT, SHORT].map(|job| laptop.start_job(job));
    wait_until("the last one to wait", || waits_for(&jobs[3], &jobs[2])).await;
    put_first(&laptop, &jobs[3]).await.unwrap();
    // It was sent before the other one, but this is what its owner has said last.
    put_first(&laptop, &jobs[2]).await.unwrap();
    wait_until("the last one to give way", || waits_for(&jobs[3], &jobs[2])).await;

    let laptop = laptop.crash_and_start_again().await;
    let [endless, second, third, fourth] =
        jobs.map(|job| laptop.node.jobs.find(job.number).unwrap());
    laptop.wait_for(fourth.number).await.unwrap();
    assert!(waits_for(&fourth, &third), "{:?}", fourth.progress.report().lines);
    assert!(third.is_done());
    assert_eq!((done_so_far(&endless), done_so_far(&second)), (0, 0));
}

#[tokio::test]
async fn jobs_that_are_put_first_together_go_in_the_order_in_which_they_are_named() {
    let laptop = Machine::named("laptop").start().await;
    let endless = laptop.start_job(ENDLESS);
    wait_for_the_first_round(&endless).await;
    let manifests = [(); 2].map(|()| laptop.write_manifest(SHORT)).to_vec();
    let submission = Submission { manifests, first: true, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await.unwrap();
    let [first, second] = [2, 3].map(|number| laptop.node.jobs.find(number).unwrap());
    wait_until("the second to wait", || waits_for(&second, &first)).await;
    endless.cancel();
    laptop.wait_for(second.number).await.unwrap();
    assert!(first.is_done());
}

#[tokio::test]
async fn whoever_comes_first_brings_along_those_that_it_needs() {
    let laptop = Machine::named("laptop").start().await;
    let endless = laptop.start_job(ENDLESS);
    wait_for_the_first_round(&endless).await;
    let other = laptop.start_job(SHORT);
    let manifest = laptop.write_manifest(SHORT);
    let train = laptop.start_from(&manifest).unwrap();
    let next = laptop.start_from(&write_next_to(&manifest, "job.toml/state")).unwrap();
    wait_until("the training to wait", || waits_for(&train, &other)).await;

    let answer = put_first(&laptop, &next).await.unwrap();
    assert!(answer.ends_with("\nSo does job 3, because job 4 needs its results."), "{answer}");
    // Whoever is sent as the first does the same.
    let again = write_next_to(&manifest, "job.toml/state");
    let submission = Submission { manifests: vec![again], first: true, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await.unwrap();
    let last = laptop.node.jobs.list().pop().unwrap();
    assert_eq!(*train.precedence.borrow(), *last.precedence.borrow());

    endless.cancel();
    laptop.wait_for(next.number).await.unwrap();
    assert!(train.is_done());
    // It may do a round while the last one is still reading what the training has made.
    assert!(done_so_far(&other) <= 1, "{:?}", other.progress.report().lines);
}

#[tokio::test]
async fn only_a_whole_job_that_is_under_way_can_come_first() {
    let laptop = Machine::named("laptop").start().await;
    let split = Job { work: "kind = \"map\"\nunits = 2", ..ENDLESS };
    let job = laptop.start_job(split);
    let reason = "job is split into 2 units, which run next to those of other jobs. Only a job \
                  that one machine at a time does can come first";
    assert_eq!(put_first(&laptop, &job).await.unwrap_err(), reason);

    let manifests = [SHORT, split].map(|job| laptop.write_manifest(job)).to_vec();
    let submission = Submission { manifests, first: true, ..Submission::default() };
    assert_eq!(laptop.command(Request::Submit(submission)).await.unwrap_err(), reason);
    assert_eq!(laptop.node.jobs.list().len(), 1, "not even the first of them has started");

    job.cancel();
    job.progress.wait_for_the_end().await;
    let done = laptop.start_job(SHORT);
    laptop.wait_for(done.number).await.unwrap();
    let error = put_first(&laptop, &done).await.unwrap_err();
    assert_eq!(error, "job 2 has already ended: done");
}

/// Whatever it came before may have ended long ago.
#[tokio::test]
async fn a_job_that_is_resumed_waits_like_any_other() {
    let laptop = Machine::named("laptop").start().await;
    let urgent = send_first(&laptop, ENDLESS).await;
    wait_for_the_first_round(&urgent).await;
    urgent.cancel();
    urgent.progress.wait_for_the_end().await;
    let other = laptop.start_job(ENDLESS);
    wait_for_the_first_round(&other).await;
    let again = laptop.start_again(urgent.number).unwrap();
    wait_until("it to wait", || waits_for(&again, &other)).await;
}

#[tokio::test]
async fn the_page_says_which_jobs_could_come_before_others() {
    let laptop = Machine::named("laptop").start().await;
    let endless = laptop.start_job(ENDLESS);
    wait_for_the_first_round(&endless).await;
    let next = laptop.start_job(SHORT);
    let split = laptop.start_job(Job { work: "kind = \"map\"\nunits = 2", ..ENDLESS });
    let page = Browser::open(&laptop).await;
    let could_come_first = async || {
        let jobs = page.status().await["jobs"].clone();
        let numbers = jobs.as_array().unwrap().iter().filter(|job| job["could_come_first"] == true);
        numbers.map(|job| job["number"].as_u64().unwrap() as u32).collect::<Vec<_>>()
    };
    assert_eq!(could_come_first().await, [next.number]);
    page.command(json!({"PutFirst": {"job": next.number}})).await.unwrap();
    assert_eq!(could_come_first().await, [endless.number]);

    // Before it is sent, a job can be looked at in both ways.
    let manifest = laptop.write_manifest(SHORT);
    split.cancel();
    split.progress.wait_for_the_end().await;
    for (first, state) in
        [(false, "after job 1"), (true, "after the round of job 1 that is running")]
    {
        let question = format!("/candidates?path={}&first={first}", manifest.display());
        let words = page.ask(&question).await["machines"][0]["words"].clone();
        assert!(words.as_str().unwrap().starts_with(state), "{words}");
    }
}
