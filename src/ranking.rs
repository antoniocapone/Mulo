//! Compares all attempts at the same job, from the best to the worst.
//!
//! Whoever tries several settings wants to know which were the best, and with which result.
//! `metrics.rs` shows all the numbers of some jobs, and this only the one that matters: the
//! one that the manifest names with `best`.

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, ensure};
use serde::Serialize;

use crate::job_settings::Setting;
use crate::jobs::Job;
use crate::metrics::{self, Value};
use crate::node::Node;
use crate::progress::UnitState;

/// One row for each attempt.
#[derive(Debug, PartialEq, Serialize)]
pub struct Ranking {
    /// The names of the settings that are not the same in all of them.
    pub settings: Vec<String>,
    /// The number that tells which is better, such as `loss`. Without it they are in the
    /// order in which they were sent.
    pub measure: Option<String>,
    pub rows: Vec<Attempt>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Attempt {
    pub job: u32,
    /// One for each name.
    pub settings: Vec<String>,
    /// What it has arrived at in its best round, if it has got there.
    pub result: Option<String>,
    /// The number of that round, which its folder has too.
    pub round: Option<u32>,
    /// Who has done that round.
    pub on: Option<String>,
    /// How it is going, or how it has ended.
    pub state: String,
}

/// Compares the jobs that were sent with this manifest.
pub fn of(node: &Node, manifest: &Path) -> Result<Ranking> {
    let mut jobs = node.jobs.list();
    jobs.retain(|job| job.path == manifest);
    ensure!(!jobs.is_empty(), "no job was sent with {}", manifest.display());
    // The manifest may have changed since the first ones.
    let goal = jobs.last().and_then(|job| job.manifest.best().cloned());
    let best_of = |job: &Job| {
        let best = job.progress.report().best.clone();
        best.filter(|best| Some(&best.goal) == goal.as_ref())
    };
    if let Some(goal) = &goal {
        jobs.sort_by(|one, other| match (best_of(one), best_of(other)) {
            (Some(one), Some(other)) if goal.prefers(one.value, other.value) => Ordering::Less,
            (Some(one), Some(other)) if goal.prefers(other.value, one.value) => Ordering::Greater,
            // Those that have not got there yet come last.
            (one, other) => other.is_some().cmp(&one.is_some()),
        });
    }

    let names = names_of_settings(&jobs);
    let attempt = |job: &Arc<Job>| {
        let best = best_of(job);
        let on = best.as_ref().and_then(|best| {
            let report = job.progress.report();
            match report.rounds.get(best.round as usize)?.as_slice() {
                [UnitState::DoneBy(worker)] => Some(node.name_of(*worker)),
                _ => None,
            }
        });
        let value = |name| job.manifest.settings.get(name).map(Setting::to_string);
        Attempt {
            job: job.number,
            settings: names.iter().map(|name| value(name).unwrap_or_default()).collect(),
            result: best.as_ref().map(|best| Value::Number(best.value).to_string()),
            round: best.map(|best| best.round),
            on,
            state: job.describe(),
        }
    };
    let rows = jobs.iter().map(attempt).collect();
    Ok(Ranking { rows, measure: goal.map(|goal| goal.name().to_owned()), settings: names })
}

/// Those that say something about the difference between these jobs, or all if none does.
fn names_of_settings(jobs: &[Arc<Job>]) -> Vec<String> {
    let mut names: Vec<&String> =
        jobs.iter().flat_map(|job| job.manifest.settings.keys()).collect();
    names.sort();
    names.dedup();
    let differs = |name: &&String| {
        let mut values = jobs.iter().map(|job| job.manifest.settings.get(*name));
        let first = values.next();
        values.any(|value| Some(value) != first)
    };
    let different: Vec<&String> = names.iter().copied().filter(differs).collect();
    let chosen = if different.is_empty() { names } else { different };
    chosen.into_iter().cloned().collect()
}

/// The table as the terminal shows it.
pub fn describe(ranking: &Ranking) -> Vec<String> {
    let measure = ranking.measure.clone();
    let mut titles = ranking.settings.clone();
    titles.extend(measure.iter().cloned());
    if measure.is_some() {
        titles.push("best round".into());
    }
    titles.push("job".into());
    let row = |attempt: &Attempt| {
        let mut cells = attempt.settings.clone();
        if measure.is_some() {
            let round = attempt.round.map(|round| round.to_string());
            cells.extend([attempt.result.clone(), round].map(Option::unwrap_or_default));
        }
        cells.push(attempt.job.to_string());
        cells
    };
    let numbers: Vec<Vec<String>> =
        [titles].into_iter().chain(ranking.rows.iter().map(row)).collect();
    let words = |attempt: &Attempt| match &attempt.on {
        Some(name) => format!("{}, on {name}", attempt.state),
        None => attempt.state.clone(),
    };
    let words = [String::new()].into_iter().chain(ranking.rows.iter().map(words));
    let lines = metrics::align(&numbers).into_iter().zip(words);
    let mut lines: Vec<String> =
        lines.map(|(numbers, words)| format!("{numbers}  {words}").trim_end().to_owned()).collect();
    if measure.is_none() {
        lines.push(
            "\nTo see the best first, say in the manifest which number matters, for example best \
             = \"lowest loss\" under [work]."
                .into(),
        );
    }
    lines
}
