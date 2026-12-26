//! Keeps the best state of a training, besides the last one.
//!
//! A network that learns for too long may get worse on what it has never seen.
//! So a manifest can say which of the metrics tells how good a round is, as in
//! `best = "lowest loss"`. The state of the best round then has a place of its
//! own, where no later round replaces it.

use std::fmt;

use anyhow::{Error, Result, bail};
use serde::{Deserialize, Serialize};

use crate::job::UnitFile;
use crate::jobs::Job;
use crate::metrics::{self, Value};
use crate::saving::ResultsFolder;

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
        Ok(value) => value,
        // The network may be fine all the same, so this is no reason to stop.
        Err(reason) => return Ok(format!(", but it cannot be the best, because {reason}")),
    };
    // If our owner has deleted the best state, the search starts over.
    let before = job.progress.report().best.clone().filter(|_| results.has_best(state));
    if before.is_some_and(|best| best.round == round || !goal.prefers(value, best.value)) {
        return Ok(String::new());
    }
    let best = BestRound { round, goal: goal.clone(), value };
    results.save_best(&best, state)?;
    let news = format!(", and it is the best so far: {} is {}", goal.name, Value::Number(value));
    job.progress.show_best(best);
    Ok(news)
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
    fn a_goal_says_which_of_two_values_is_better_and_the_first_wins_if_they_are_the_same() {
        let (lowest, highest) = (goal("lowest loss"), goal("highest loss"));
        assert!(lowest.prefers(0.1, 0.2) && !lowest.prefers(0.2, 0.1));
        assert!(highest.prefers(0.2, 0.1) && !highest.prefers(0.1, 0.2));
        assert!(!lowest.prefers(0.1, 0.1) && !highest.prefers(0.1, 0.1));
    }
}
