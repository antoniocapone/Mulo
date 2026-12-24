//! What a job does on a single machine.

use std::fs;

use crate::simulation::{Job, SimulatedNode, remaining_error};

const INFERENCE: Job = Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 6", limits: "" };

#[tokio::test]
async fn every_unit_leaves_its_own_results() {
    let node = SimulatedNode::start("alone");
    let results = node.submit(INFERENCE).await.unwrap();
    for unit in 0..6 {
        let answers = fs::read(results.join(format!("unit-{unit}/answers.json"))).unwrap();
        let answers: serde_json::Value = serde_json::from_slice(&answers).unwrap();
        let first = answers["answers"][0].as_f64().unwrap();
        assert!((first - f64::from(unit * 10)).abs() < 0.001, "unit {unit} answered {first}");
    }
}

#[tokio::test]
async fn each_round_continues_from_the_previous_one() {
    let node = SimulatedNode::start("alone");
    let training = |work| Job { run: r#"["train", "40"]"#, work, limits: "" };
    let one = "kind = \"rounds\"\nrounds = 1\nunits = 2\nstate = \"state.safetensors\"";
    let five = one.replace("rounds = 1", "rounds = 5");

    let after_one = node.submit(training(one)).await.unwrap();
    let after_five = node.submit(training(&five)).await.unwrap();
    let (one, five) = (remaining_error(&after_one), remaining_error(&after_five));
    assert!(five < one / 5.0, "the error only went from {one} to {five}");
}

#[tokio::test]
async fn a_unit_that_keeps_failing_stops_the_job_and_says_why() {
    let node = SimulatedNode::start("alone");
    let error = node.submit(Job { run: r#"["nonsense"]"#, ..INFERENCE }).await.unwrap_err();
    assert!(error.contains("there is no program \"nonsense\""), "{error}");
}

#[tokio::test]
async fn a_job_too_large_for_every_machine_says_so() {
    let node = SimulatedNode::start("alone");
    let error = node.submit(Job { limits: "cpus = 64", ..INFERENCE }).await.unwrap_err();
    assert!(error.contains("alone: it lends 4 CPUs, but the job needs 64"), "{error}");
}
