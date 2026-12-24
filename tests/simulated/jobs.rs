//! What a job does on a single machine.

use std::fs;

use crate::simulation::{Job, Machine, remaining_error};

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
async fn a_unit_that_keeps_failing_stops_the_job_and_says_why() {
    let machine = Machine::named("laptop").start().await;
    let job = machine.submit(Job { run: r#"["nonsense"]"#, ..INFERENCE }).await;
    let error = job.err().unwrap();
    assert!(error.contains("there is no program \"nonsense\""), "{error}");
}
