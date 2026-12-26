//! Measures how well things work. These are not tests, because there is no
//! right answer: they print the tables in docs/plan.md.
//!
//!     cargo test --test simulated measure -- --ignored --nocapture --test-threads 1

use std::time::Duration;

use mulo::runner::fake::Behaviour;
use tokio::task::JoinSet;

use crate::cheaters::{CHEATERS, INFERENCE, TRAINING};
use crate::credits::{compete, earn_and_spend};
use crate::receipts::friend_helper_and_newcomer;
use crate::simulation::{Job, Machine, introduce};

const JOBS: usize = 20;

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
        let results = earn_and_spend(Duration::from_secs(3)).await;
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
        compete(&others, Duration::from_secs(2)).await;
        for (total, other) in totals.iter_mut().zip(&others) {
            *total += large.history_with(other).given;
        }
    }
    let all: f64 = totals.iter().sum();
    for (name, given) in ["friend", "helper", "newcomer"].iter().zip(totals) {
        println!("| {name} | {:.0}% |", 100.0 * given / all);
    }
}
