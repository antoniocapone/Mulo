//! Measures how well things work. These are not tests, because there is no
//! right answer: they print the tables in docs/measurements.md.
//!
//!     cargo test --test simulated measure -- --ignored --nocapture --test-threads 1

use std::sync::Arc;
use std::time::Instant;

use futures_util::future::join_all;
use mulo::jobs;
use mulo::runner::fake::Behaviour;
use tokio::task::JoinSet;

use crate::cheaters::{CHEATERS, INFERENCE, TRAINING};
use crate::credits::{compete, earn_and_spend};
use crate::receipts::friend_helper_and_newcomer;
use crate::simulation::{Job, Machine, introduce};

const JOBS: usize = 20;
/// It takes two seconds on a fast machine, and forty on a slow one.
const WHOLE: Job = Job {
    run: r#"["train", "2000"]"#,
    work: "kind = \"rounds\"\nrounds = 4\nunits = 1\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it measures, so it cannot fail"]
async fn measure_how_many_cheaters_are_found() {
    let checked = Job { verify: r#"check = ["check"]"#, ..TRAINING };
    println!("\nWorkers found out of {JOBS}, and how many units they did before that.\n");
    println!("| Worker | Same kind | Other kind, with a tolerance | Other kind, with a check |");
    println!("|---|---|---|---|");
    for behaviour in CHEATERS.into_iter().chain([Behaviour::Honest]) {
        print!("| {behaviour:?} |");
        for (kind, job) in [("laptop", TRAINING), ("pc", INFERENCE), ("pc", checked)] {
            let jobs: JoinSet<_> =
                (0..JOBS).map(|_| units_until_found(behaviour, kind, job)).collect();
            let found: Vec<usize> = jobs.join_all().await.into_iter().flatten().collect();
            let units = found.iter().sum::<usize>() as f64 / found.len().max(1) as f64;
            print!(" {}, after {units:.1} units |", found.len());
        }
        println!();
    }
}

/// Runs a job with a new worker. Returns how many units it got before it was
/// found out, if it was.
async fn units_until_found(
    behaviour: Behaviour,
    kind: &'static str,
    job: Job<'static>,
) -> Option<usize> {
    let laptop = Machine::named("laptop").start().await;
    let worker = Machine { behaviour, kind, ..Machine::named("worker") }.start().await;
    introduce(&laptop, &worker).await;
    let job = laptop.submit(job).await.unwrap();
    let is_found = job.has_shown("worker gave a wrong result") || job.has_shown("not using worker");
    is_found.then(|| job.units_started_on("worker"))
}

#[test]
#[ignore = "it measures, so it cannot fail"]
fn measure_how_much_work_is_repeated() {
    println!("\n| Units done by a worker | Repeated by others |\n|---|---|");
    let mut confirmed = 0.0;
    for unit in 1..=10_000_u32 {
        confirmed += mulo::verify::chance_of_repeating(confirmed as u32, 0.0);
        if [10, 100, 1000, 10_000].contains(&unit) {
            println!("| {unit} | {confirmed:.0} ({:.1}%) |", 100.0 * confirmed / f64::from(unit));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it measures, so it cannot fail"]
async fn measure_how_a_machine_is_shared() {
    println!("\n| Machine | Part of the work it did before | Part of the machine it gets |");
    println!("|---|---|---|");
    let mut totals = [(0.0, 0.0); 3];
    for _ in 0..5 {
        let results = earn_and_spend(200).await;
        for ((earned, spent), result) in totals.iter_mut().zip(results) {
            *earned += result.0;
            *spent += result.1;
        }
    }
    let all_earned: f64 = totals.iter().map(|(earned, _)| earned).sum();
    let all_spent: f64 = totals.iter().map(|(_, spent)| spent).sum();
    for (name, (earned, spent)) in ["generous", "modest", "newcomer"].iter().zip(totals) {
        let (before, after) = (100.0 * earned / all_earned, 100.0 * spent / all_spent);
        println!("| {name} | {before:.0}% | {after:.0}% |");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it measures, so it cannot fail"]
async fn measure_what_work_for_a_friend_is_worth() {
    println!("\n| Machine | Part of the large machine it gets |\n|---|---|");
    let mut totals = [0.0; 3];
    for _ in 0..5 {
        let (large, others) = friend_helper_and_newcomer().await;
        compete(&others, 150).await;
        for (total, other) in totals.iter_mut().zip(&others) {
            *total += large.history_with(other).given;
        }
    }
    let all: f64 = totals.iter().sum();
    for (name, given) in ["friend", "helper", "newcomer"].iter().zip(totals) {
        println!("| {name} | {:.0}% |", 100.0 * given / all);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "it measures, so it cannot fail"]
async fn measure_when_several_trainings_are_done() {
    println!("\n| Trainings | Machines | Done after |\n|---|---|---|");
    let slow = Machine { speed: 200.0, ..Machine::named("laptop") }.start().await;
    let fast = Machine { speed: 4000.0, kind: "pc", ..Machine::named("pc") }.start().await;
    introduce(&slow, &fast).await;
    let start = Instant::now();
    let jobs = [(); 3].map(|()| slow.start_job(WHOLE));
    println!("| 3 | A laptop, and a pc 20 times faster | {} |", ends_of(&jobs, start).await);

    let start = Instant::now();
    let mut jobs = Vec::new();
    for _ in 0..4 {
        jobs.push(slow.start_job_on(&["pc"], WHOLE).await);
    }
    println!("| 4, sent to the pc | The same | {} |", ends_of(&jobs, start).await);

    let equal = ["laptop", "pc", "tablet"]
        .map(|name| Machine { speed: 4000.0, kind: name, ..Machine::named(name) }.start());
    let equal = join_all(equal).await;
    introduce(&equal[0], &equal[1]).await;
    introduce(&equal[0], &equal[2]).await;
    let start = Instant::now();
    let jobs = [(); 3].map(|()| equal[0].start_job(WHOLE));
    println!("| 3 | Three, as fast as each other | {} |", ends_of(&jobs, start).await);
}

/// When each of the jobs ends, in the order in which they were sent.
async fn ends_of(jobs: &[Arc<jobs::Job>], start: Instant) -> String {
    let end_of = async |job: &Arc<jobs::Job>| {
        job.progress.wait_for_the_end().await;
        format!("{:.1}", start.elapsed().as_secs_f64())
    };
    format!("{} seconds", join_all(jobs.iter().map(end_of)).await.join(", "))
}
