//! What a job does on a single machine.

use std::fs;
use std::io::{self, ErrorKind};

use anyhow::Result;
use mulo::commands::Request;
use mulo::control;
use mulo::progress::End;

use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, next_end, remaining_error, wait_until,
};

const INFERENCE: Job =
    Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 6", limits: "", verify: "" };

#[tokio::test]
async fn every_unit_leaves_its_own_results() {
    let machine = Machine::named("laptop").start().await;
    let job = machine.submit(INFERENCE).await.unwrap();
    for unit in 0..6 {
        let answers = fs::read(job.results.join(format!("unit-{unit}/answers.json"))).unwrap();
        let answers: serde_json::Value = serde_json::from_slice(&answers).unwrap();
        let first = answers["answers"][0].as_f64().unwrap();
        assert!((first - f64::from(unit * 10)).abs() < 0.001, "unit {unit} answered {first}");
    }
}

#[tokio::test]
async fn each_round_continues_from_the_previous_one() {
    let machine = Machine::named("laptop").start().await;
    let training = |work| Job { run: r#"["train", "40"]"#, work, ..INFERENCE };
    let one = "kind = \"rounds\"\nrounds = 1\nunits = 2\nstate = \"state.safetensors\"";
    let five = one.replace("rounds = 1", "rounds = 5");

    let after_one = machine.submit(training(one)).await.unwrap();
    let after_five = machine.submit(training(&five)).await.unwrap();
    let (one, five) = (remaining_error(&after_one.results), remaining_error(&after_five.results));
    assert!(five < one / 5.0, "the error only went from {one} to {five}");
}

#[tokio::test]
async fn a_training_can_start_from_the_state_that_another_has_left() {
    let machine = Machine::named("laptop").start().await;
    let work = "kind = \"rounds\"\nrounds = 1\nunits = 1\nstate = \"state.safetensors\"";
    let training = Job { run: r#"["train", "40"]"#, work, ..INFERENCE };
    let first = machine.submit(training).await.unwrap();

    let manifest = machine.write_manifest(training);
    let inputs = format!("[inputs]\nstate = {:?}\n", first.results.join("state"));
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, inputs + &text).unwrap();
    let second = machine.start_from(&manifest).unwrap().number;
    let second = machine.wait_for(second).await.unwrap();
    let (first, second) = (remaining_error(&first.results), remaining_error(&second.results));
    assert!(second < first / 2.0, "the error only went from {first} to {second}");
}

#[tokio::test]
async fn a_unit_that_keeps_failing_stops_the_job_and_says_why() {
    let machine = Machine::named("laptop").start().await;
    let job = machine.submit(Job { run: r#"["nonsense"]"#, ..INFERENCE }).await;
    let error = job.err().unwrap();
    assert!(error.contains("there is no program \"nonsense\""), "{error}");
}

/// The units run one at a time, for a tenth of a second each.
const ONE_BY_ONE: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 10",
    limits: "cpus = 4",
    verify: "",
};

#[tokio::test]
async fn a_cancelled_job_keeps_the_results_that_were_ready() {
    let machine = Machine::named("laptop").start().await;
    let job = machine.start_job(ONE_BY_ONE);
    let result_of = |unit| job.results.join(format!("unit-{unit}/state.safetensors"));
    wait_until("the first results", || result_of(1).exists()).await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
    assert!(result_of(0).exists() && result_of(1).exists() && !result_of(9).exists());
}

#[tokio::test]
async fn a_job_that_fails_keeps_the_results_that_were_ready() {
    let machine = Machine::named("laptop").start().await;
    let job = machine.start_job(Job { run: r#"["stumble", "3"]"#, ..ONE_BY_ONE });
    let error = machine.wait_for(job.number).await.err().unwrap();
    assert!(error.contains("unit 3 failed again"), "{error}");
    assert!(job.results.join("unit-2/answers.json").exists());
}

#[tokio::test]
async fn whoever_wants_to_know_hears_when_a_job_ends() {
    let machine = Machine::named("laptop").start().await;
    let mut ended = machine.node.jobs.ended.subscribe();
    machine.start_job(INFERENCE);
    let job = next_end(&mut ended).await;
    assert!(job.is_done() && job.sent_at.is_some());

    machine.start_job(Job { run: r#"["nonsense"]"#, ..INFERENCE });
    let job = next_end(&mut ended).await;
    assert!(job.describe().starts_with("failed") && job.sent_at.is_some());
}

#[tokio::test]
async fn a_job_goes_on_when_the_terminal_that_sent_it_is_closed() {
    let machine = Machine::named("laptop").start().await;
    let started = wait_until("the job to start", || {
        machine.node.jobs.find(1).is_ok_and(|job| done_so_far(&job) >= 1)
    });
    // The command is dropped halfway, as when its terminal is closed.
    tokio::select! {
        end = submit_from_a_terminal(&machine, |_| Ok(())) => panic!("it ended at once: {end:?}"),
        () = started => {}
    }
    let job = machine.node.jobs.find(1).unwrap();
    assert_eq!(job.progress.wait_for_the_end().await, End::Done);
}

#[tokio::test]
async fn a_job_goes_on_when_whoever_reads_its_news_has_seen_enough() {
    let machine = Machine::named("laptop").start().await;
    // As in "mulo submit trial.toml | head -1".
    let mut lines = 0;
    let read_one = |_| {
        lines += 1;
        if lines == 1 { Ok(()) } else { Err(ErrorKind::BrokenPipe.into()) }
    };
    submit_from_a_terminal(&machine, read_one).await.unwrap();
    let job = machine.node.jobs.find(1).unwrap();
    assert_eq!(job.progress.wait_for_the_end().await, End::Done);
}

/// Sends a job as its owner does, and waits as long as the terminal is open.
async fn submit_from_a_terminal(
    machine: &SimulatedNode,
    show: impl FnMut(String) -> io::Result<()>,
) -> Result<()> {
    machine.listen();
    let folder = &machine.node.folder;
    wait_until("the node to listen", || folder.join("control.sock").exists()).await;
    let manifest = machine.write_manifest(ONE_BY_ONE);
    let request = Request::Submit {
        manifests: vec![manifest],
        results: None,
        on: Vec::new(),
        units: None,
        follow: true,
    };
    control::ask(folder, request, show).await
}
