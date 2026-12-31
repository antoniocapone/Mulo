//! Trainings with settings, which their owner changes from one attempt to the next.

use std::collections::BTreeSet;
use std::path::Path;

use mulo::commands::{Request, Submission};

use crate::page::Browser;
use crate::simulation::{Job, Machine, SimulatedNode, edit, wait_until};

/// It learns faster with more steps.
const TRAINING: Job = Job {
    run: r#"["measure", "{steps}"]"#,
    work: "kind = \"rounds\"\nrounds = 2\nunits = 1\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"\n[settings]\nsteps = 100",
    limits: "cpus = 2",
    verify: "",
};

fn texts(all: &[&str]) -> Vec<String> {
    all.iter().map(|text| text.to_string()).collect()
}

async fn send(
    laptop: &SimulatedNode,
    manifest: &Path,
    set: &[&str],
    tried: &[&str],
) -> Result<String, String> {
    let (manifests, set, tried) = (vec![manifest.to_owned()], texts(set), texts(tried));
    let submission = Submission { manifests, set, tried, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await
}

async fn wait_for_all(laptop: &SimulatedNode) {
    for job in laptop.node.jobs.list() {
        laptop.wait_for(job.number).await.unwrap();
    }
}

#[tokio::test]
async fn every_value_gets_a_training_of_its_own() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    let answer = send(&laptop, &manifest, &[], &["steps=100,300,200"]).await.unwrap();
    assert!(answer.contains("job 2 has started, with steps 300"), "{answer}");
    wait_for_all(&laptop).await;
    let jobs = laptop.node.jobs.list();
    let results: BTreeSet<_> = jobs.iter().map(|job| &job.results).collect();
    assert_eq!(results.len(), 3);
    for (job, steps) in jobs.iter().zip(["100", "300", "200"]) {
        let said = &job.progress.report().lines;
        assert!(
            said.iter().any(|line| line.contains(&format!("measure: {steps} steps"))),
            "{said:?}"
        );
    }
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(shown.contains("steps 300"), "{shown}");
}

#[tokio::test]
async fn attempts_are_shown_from_the_best_to_the_worst() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    let other = laptop.write_manifest(TRAINING);
    send(&laptop, &manifest, &[], &["steps=100,300,200"]).await.unwrap();
    send(&laptop, &other, &["steps=900"], &[]).await.unwrap();
    wait_for_all(&laptop).await;
    let ask = Request::ShowRanking { manifest: manifest.clone() };
    let shown = laptop.command(ask).await.unwrap();
    let rows: Vec<Vec<&str>> =
        shown.lines().map(|line| line.split_whitespace().collect()).collect();
    assert_eq!(rows[0], ["steps", "loss", "best", "round", "job"]);
    let order: Vec<&str> = rows[1..].iter().map(|row| row[0]).collect();
    assert_eq!(order, ["300", "200", "100"], "{shown}");
    let best = laptop.node.jobs.find(2).unwrap().progress.report().best.clone().unwrap();
    assert_eq!(rows[1][2..], [&*best.round.to_string(), "2", "done,", "on", "laptop"]);

    // The page shows the same.
    let browser = Browser::open(&laptop).await;
    let ranking = browser.ask("/ranking?job=1").await;
    assert_eq!(ranking["rows"][0]["settings"][0], "300");
    let status = browser.status().await;
    let mut shown = status["jobs"].as_array().unwrap().iter().map(|job| &job["settings"]);
    assert!(shown.any(|settings| settings == "steps 300"));
}

/// Its owner has chosen the settings when they sent it, and has forgotten which they were.
#[tokio::test]
async fn a_job_that_goes_on_keeps_its_settings() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    send(&laptop, &manifest, &["steps=300"], &[]).await.unwrap();
    laptop.wait_for(1).await.unwrap();
    edit(&manifest, "rounds = 2", "rounds = 3");
    let laptop = laptop.crash_and_start_again().await;
    laptop.command(Request::Resume { job: 1, on: None, units: None, follow: false }).await.unwrap();
    laptop.wait_for(1).await.unwrap();
    let job = laptop.node.jobs.find(1).unwrap();
    wait_until("the end", || job.is_done()).await;
    let said = &job.progress.report().lines;
    assert!(said.iter().any(|line| line.contains("measure: 300 steps")), "{said:?}");
    assert!(!said.iter().any(|line| line.contains("measure: 100 steps")), "{said:?}");
}

#[tokio::test]
async fn a_recipe_remembers_its_settings() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    send(&laptop, &manifest, &[], &["steps=100,300"]).await.unwrap();
    wait_for_all(&laptop).await;
    let shown = laptop.command(Request::ShowMetrics { jobs: vec![1, 2] }).await.unwrap();
    assert!(shown.contains("steps: 300 instead of 100"), "{shown}");
    let recipe = laptop.node.jobs.find(2).unwrap().results.with_extension("recipe");
    send(&laptop, &recipe.join("job.toml"), &[], &[]).await.unwrap();
    laptop.wait_for(3).await.unwrap();
    let again = laptop.node.jobs.find(3).unwrap();
    assert_eq!(again.manifest.settings["steps"].to_string(), "300");
}

/// Nothing is sent if there is a mistake in any of them.
#[tokio::test]
async fn a_setting_that_does_not_exist_is_a_mistake() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    let error = send(&laptop, &manifest, &[], &["step=1,2"]).await.unwrap_err();
    assert!(error.contains("no setting called \"step\", only steps"), "{error}");
    edit(&manifest, "{steps}", "100");
    let error = send(&laptop, &manifest, &[], &[]).await.unwrap_err();
    assert!(error.contains("nothing uses the setting \"steps\""), "{error}");
    assert!(laptop.node.jobs.list().is_empty());
}
