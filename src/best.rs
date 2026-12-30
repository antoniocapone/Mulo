//! Keeps the best state of a training, besides the last one, and ends a training
//! that no longer gets better.
//!
//! A network that learns for too long may get worse on what it has never seen.
//! So a manifest can say which of the metrics tells how good a round is, as in
//! `best = "lowest loss"`. The state of the best round then has a place of its
//! own, where no later round replaces it. With `patience = 10`, the training also
//! ends once ten rounds in a row were no better.

use std::fmt;

use anyhow::{Error, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::job::UnitFile;
use crate::jobs::Job;
use crate::metrics::{self, Value};
use crate::quantity::count;
use crate::saving::{self, ResultsFolder};

/// What makes a round better than the others, such as `highest accuracy`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Goal {
    order: Order,
    /// One of the metrics.
    name: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Order {
    Lowest,
    Highest,
}

/// The best round of a job so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BestRound {
    pub round: u32,
    /// What it was chosen for.
    pub goal: Goal,
    pub value: f64,
}

/// Compares a round that is over with the best one so far, and keeps its state if
/// it is better. Returns what to add to "round 3 is done".
pub fn compare(job: &Job, results: &ResultsFolder, round: u32, state: &UnitFile) -> Result<String> {
    let Some(goal) = job.manifest.best() else { return Ok(String::new()) };
    let value = match metrics::average(job, round, &goal.name) {
        Ok(value) if value.is_finite() => value,
        Ok(value) => {
            let value = Value::Number(value);
            return Ok(format!(
                ", but it cannot be the best, because its {} is {value}",
                goal.name
            ));
        }
        // The network may be fine all the same, so this is no reason to stop.
        Err(reason) => return Ok(format!(", but it cannot be the best, because {reason}")),
    };
    // If our owner has deleted the best state, the search starts over.
    let before = job.progress.report().best.clone().filter(|_| results.has_best(state));
    let is_no_better = |best: &BestRound| best.round == round || !goal.prefers(value, best.value);
    if let Some(best) = before.filter(is_no_better) {
        return Ok(warn(job, &best, round));
    }
    let best = BestRound { round, goal: goal.clone(), value };
    results.save_best(&best, state)?;
    let news = format!(", and it is the best so far: {} is {}", goal.name, Value::Number(value));
    job.progress.show_best(best);
    Ok(news)
}

/// What to add if a round was no better than the best, and a few more of them would be
/// the end of the training.
fn warn(job: &Job, best: &BestRound, round: u32) -> String {
    let Some(patience) = job.manifest.patience() else { return String::new() };
    let done = round + 1;
    let left = patience.saturating_sub(rounds_in_vain(Some(best), job.resumed_at, done));
    let to_go = job.manifest.rounds().saturating_sub(done);
    if best.round == round || left == 0 || left >= to_go {
        return String::new();
    }
    format!(", but round {} was better: {left} more like this and the training ends", best.round)
}

/// How many of the last rounds were no better than one before them. When our owner
/// resumes a job, the count starts again.
fn rounds_in_vain(best: Option<&BestRound>, resumed_at: u32, done: u32) -> u32 {
    let first = best.map_or(0, |best| best.round + 1).max(resumed_at);
    done.saturating_sub(first)
}

/// Says why a training ends after these rounds although it has more to do, if it does.
/// Fails if nobody can tell whether it gets better.
pub fn reason_to_end(job: &Job, done: u32) -> Result<Option<String>> {
    let (Some(goal), Some(patience)) = (job.manifest.best(), job.manifest.patience()) else {
        return Ok(None);
    };
    let best = job.progress.report().best.clone();
    let in_vain = rounds_in_vain(best.as_ref(), job.resumed_at, done);
    if in_vain < patience {
        return Ok(None);
    }
    let Some(best) = best else {
        bail!(
            "after {} there still is no number called \"{}\" among the metrics, so nobody can \
             tell whether this training gets better: correct \"best\" in {}, or the script",
            count(done, "round"),
            goal.name,
            job.path.display()
        );
    };
    let rounds = match in_vain {
        1 => "the last round was".to_owned(),
        _ => format!("the last {in_vain} rounds were"),
    };
    Ok(Some(format!(
        "{rounds} no better than round {}, so the training ends here, after {done} of {}. To go on \
         all the same, run \"mulo resume {}\"",
        best.round,
        count(job.manifest.rounds(), "round"),
        job.number
    )))
}

/// Fails if a training that has to get better has gone wrong in this round, which has
/// left something like NaN. Later rounds would start from there, and be of no use.
pub fn check(job: &Job, round: u32) -> Result<()> {
    let (Some(goal), Some(_)) = (job.manifest.best(), job.manifest.patience()) else {
        return Ok(());
    };
    // A number that is missing says nothing about the network.
    let value = metrics::average(job, round, &goal.name).unwrap_or_default();
    ensure!(
        value.is_finite(),
        "the training has gone wrong, because the {} of round {round} is {}. This round does not \
         count, and what it has left is in {}. With the same scripts it would happen again, so \
         change something before you go on",
        goal.name,
        Value::Number(value),
        saving::folder_of_round(&job.results, round).display()
    );
    Ok(())
}

impl Goal {
    fn prefers(&self, one: f64, other: f64) -> bool {
        match self.order {
            Order::Lowest => one < other,
            Order::Highest => one > other,
        }
    }
}

/// As in `round 3, whose loss is 0.0595`.
impl fmt::Display for BestRound {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        let BestRound { round, goal, value } = self;
        write!(text, "round {round}, whose {} is {}", goal.name, Value::Number(*value))
    }
}

impl TryFrom<String> for Goal {
    type Error = Error;

    fn try_from(text: String) -> Result<Goal> {
        let words = text.split_once(' ').map(|(order, name)| (order, name.trim()));
        let (order, name) = match words {
            Some(("lowest", name)) if !name.is_empty() => (Order::Lowest, name),
            Some(("highest", name)) if !name.is_empty() => (Order::Highest, name),
            _ => bail!(
                "\"{text}\" does not say which round is the best: write it like \"lowest loss\" \
                 or \"highest accuracy\", with the name of one of your metrics"
            ),
        };
        Ok(Goal { order, name: name.to_owned() })
    }
}

impl From<Goal> for String {
    fn from(Goal { order, name }: Goal) -> String {
        match order {
            Order::Lowest => format!("lowest {name}"),
            Order::Highest => format!("highest {name}"),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn goal(text: &str) -> Goal {
        text.to_owned().try_into().unwrap()
    }

    #[test]
    fn a_goal_is_written_as_people_say_it() {
        for text in ["lowest loss", "highest mAP50-95", "lowest validation loss"] {
            assert_eq!(String::from(goal(text)), text);
        }
        assert_eq!(goal("highest  accuracy "), goal("highest accuracy"));
        for wrong in ["loss", "lowest", "lowest ", "min loss", "Lowest loss", ""] {
            let error = Goal::try_from(wrong.to_owned()).unwrap_err().to_string();
            assert!(error.contains("write it like \"lowest loss\""), "{error}");
        }
    }

    #[test]
    fn patience_counts_from_the_best_round_or_from_when_the_job_was_resumed() {
        let round_3 = BestRound { round: 3, goal: goal("lowest loss"), value: 0.5 };
        assert_eq!(rounds_in_vain(Some(&round_3), 0, 4), 0, "the best was the last one");
        assert_eq!(rounds_in_vain(Some(&round_3), 0, 14), 10);
        assert_eq!(rounds_in_vain(Some(&round_3), 14, 14), 0);
        assert_eq!(rounds_in_vain(Some(&round_3), 14, 16), 2);
        assert_eq!(rounds_in_vain(None, 0, 5), 5, "no round could be compared");
        assert_eq!(rounds_in_vain(None, 5, 5), 0);
    }

    #[test]
    fn a_goal_says_which_of_two_values_is_better_and_the_first_wins_if_they_are_the_same() {
        let (lowest, highest) = (goal("lowest loss"), goal("highest loss"));
        assert!(lowest.prefers(0.1, 0.2) && !lowest.prefers(0.2, 0.1));
        assert!(highest.prefers(0.2, 0.1) && !highest.prefers(0.1, 0.2));
        assert!(!lowest.prefers(0.1, 0.1) && !highest.prefers(0.1, 0.1));
    }
}
