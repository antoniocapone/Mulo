//! What happens when an owner chooses the machines that work on a job.

use mulo::commands::Request;
use mulo::jobs;
use mulo::runner::fake::Behaviour;

use crate::cheaters::TRAINING;
use crate::simulation::{Job, Machine, introduce, wait_until};

/// Every machine runs one unit at a time, for a tenth of a second each.
const UNITS: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 4",
    verify: "",
};

fn has_said(job: &jobs::Job, text: &str) -> bool {
    job.progress.report().lines.iter().any(|line| line.contains(text))
}

#[tokio::test]
async fn only_the_chosen_machines_work_on_a_job() {
    let laptop = Machine::named("laptop").start().await;
    let (pc, mac) = (Machine::named("pc").start().await, Machine::named("mac").start().await);
    introduce(&laptop, &pc).await;
    introduce(&laptop, &mac).await;

    for chosen in ["laptop", "pc"] {
        let job = laptop.start_job_on(&[chosen], UNITS).await;
        let job = laptop.wait_for(job.number).await.unwrap();
        assert_eq!(job.units_started_on(chosen), 6, "{:?}", job.lines);
        assert!(!job.has_shown("to compare the results"), "nobody else may repeat its units");
    }

    let job = laptop.start_job_on(&["pc", "mac"], UNITS).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    // One of them may have done nothing but repeat the units of the other.
    assert!(job.has_shown("on pc:") && job.has_shown("on mac:"), "{:?}", job.lines);
    assert!(job.has_shown("to compare the results"), "{:?}", job.lines);
    assert!(!job.has_shown("on laptop:"), "{:?}", job.lines);
    let shown = laptop.command(Request::ShowJobs).await.unwrap();
    assert!(shown.contains("only on laptop\n") && shown.contains("only on pc\n"), "{shown}");
    assert!(shown.contains("only on pc and mac") || shown.contains("only on mac and pc"));
}

/// Nobody is going to question them, so there is nothing to wait for.
#[tokio::test]
async fn the_results_of_a_single_machine_are_saved_as_they_come() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], UNITS).await;
    wait_until("the first result", || job.results.join("unit-0").exists()).await;
    assert!(!["6 of 6 units done", "done"].contains(&job.describe().as_str()));
}

#[tokio::test]
async fn a_job_waits_for_the_machine_that_was_chosen() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    // The pc does not trust the laptop yet, so it is out of reach.
    laptop.trust(&pc);
    let job = laptop.start_job_on(&["pc"], UNITS).await;
    let is_waiting = || has_said(&job, "waiting for pc: this job runs only there");
    wait_until("the job to say what it is waiting for", is_waiting).await;

    pc.trust(&laptop);
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 6);
}

#[tokio::test]
async fn the_choice_survives_a_crash_and_a_resume() {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], UNITS).await;
    wait_until("the first result", || job.describe() == "1 of 6 units done").await;

    let laptop = laptop.crash_and_start_again().await;
    let job = laptop.node.jobs.find(job.number).unwrap();
    wait_until("the job to go on", || has_said(&job, "on pc: started")).await;
    job.cancel();
    job.progress.wait_for_the_end().await;
    assert!(!has_said(&job, "on laptop: started"));

    let job = laptop.resume(job.number).await.unwrap();
    assert!(job.units_started_on("pc") > 0 && job.units_started_on("laptop") == 0);
}

#[tokio::test]
async fn a_job_whose_machine_is_gone_can_go_on_elsewhere() {
    for elsewhere in [&["laptop"][..], &[]] {
        let laptop = Machine::named("laptop").start().await;
        let pc = Machine::named("pc").start().await;
        introduce(&laptop, &pc).await;
        let job = laptop.start_job_on(&["pc"], UNITS).await;
        wait_until("the first result", || job.describe() == "1 of 6 units done").await;
        pc.pull_the_plug();
        job.cancel();
        job.progress.wait_for_the_end().await;

        let job = laptop.resume_on(elsewhere, job.number).await.unwrap();
        assert_eq!(job.units_started_on("laptop"), 5, "{:?}", job.lines);
    }
}

/// Nobody else may repeat its units, but the job can still look at them.
#[tokio::test]
async fn the_job_s_own_check_also_looks_at_a_machine_that_was_chosen() {
    let laptop = Machine::named("laptop").start().await;
    let behaviour = Behaviour::InventsTheResult;
    let cheater = Machine { behaviour, ..Machine::named("cheater") }.start().await;
    introduce(&laptop, &cheater).await;

    let training = Job { verify: r#"check = ["check"]"#, ..TRAINING };
    let job = laptop.start_job_on(&["cheater"], training).await;
    let is_left_out = || has_said(&job, "not using cheater: it failed 2 times in a row");
    wait_until("the cheater to be left out", is_left_out).await;
    assert!(has_said(&job, "the job's check refuses it: training did not help"));
}
