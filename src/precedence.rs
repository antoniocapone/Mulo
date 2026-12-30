//! Lets some jobs of our owner come before the others.
//!
//! Whole jobs go in the order in which they were sent. But one that takes all night
//! should not keep another waiting that takes five minutes. So our owner can put a job
//! first. It gets its machine as soon as the round that is running there is over, and
//! then the other job goes on from that round. `dispatcher.rs` sees to this.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Result, ensure};

use crate::job::Manifest;
use crate::jobs::{Job, Jobs};

/// Puts a job before all others from now on. Returns what this changes.
pub fn put_first(jobs: &Jobs, number: u32) -> Result<Vec<String>> {
    let job = jobs.find(number)?;
    ensure!(!job.has_ended(), "job {number} has already ended: {}", job.describe());
    check(&job.manifest)?;
    jobs.give_precedence(&job, next(jobs))?;
    let mut answer = vec![format!(
        "Job {number} comes before your other jobs from now on. A round that is running is not \
         interrupted."
    )];
    answer.extend(bring_along(jobs, &job)?);
    Ok(answer)
}

/// Fails if a job cannot come first, because it has no machine for itself.
pub fn check(manifest: &Manifest) -> Result<()> {
    ensure!(
        manifest.is_whole(),
        "{} is split into {} units, which run next to those of other jobs. Only a job that one \
         machine at a time does can come first",
        manifest.job.name,
        manifest.units_per_round()
    );
    Ok(())
}

/// The precedence of a job that our owner puts first now.
pub fn next(jobs: &Jobs) -> u32 {
    let given = jobs.list().iter().map(|job| *job.precedence.borrow()).max();
    given.unwrap_or(0) + 1
}

/// A job cannot start before those whose results it needs. So they have to come as early
/// as it does. Returns what this changes.
pub fn bring_along(jobs: &Jobs, job: &Job) -> Result<Vec<String>> {
    let precedence = *job.precedence.borrow();
    let mut news = Vec::new();
    for other in those_it_needs(jobs, job) {
        if *other.precedence.borrow() < precedence {
            jobs.give_precedence(&other, precedence)?;
            let (first, second) = (other.number, job.number);
            news.push(format!("So does job {first}, because job {second} needs its results."));
        }
    }
    Ok(news)
}

/// The whole jobs that have to be done before this one can start.
fn those_it_needs(jobs: &Jobs, job: &Job) -> Vec<Arc<Job>> {
    let mut found = BTreeMap::new();
    let mut to_look_at: Vec<u32> = job.waits_for.iter().copied().collect();
    while let Some(number) = to_look_at.pop() {
        let is_new = !found.contains_key(&number);
        // One that our owner has deleted from the list has ended long ago.
        let other = jobs.find(number).ok().filter(|other| is_new && !other.has_ended());
        if let Some(other) = other {
            to_look_at.extend(&other.waits_for);
            found.insert(number, other);
        }
    }
    found.into_values().filter(|other| other.manifest.is_whole()).collect()
}

/// Whether there is another job that this one could come before, and does not yet.
pub fn could_come_first(jobs: &[Arc<Job>], job: &Job) -> bool {
    let is_in_line = |job: &Job| job.manifest.is_whole() && !job.has_ended();
    is_in_line(job) && jobs.iter().any(|other| is_in_line(other) && other.comes_before(job))
}
