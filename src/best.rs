//! Keeps the best state of a training, besides the last one, and ends a training
//! that no longer gets better.
//!
//! A network that learns for too long may get worse on what it has never seen.
//! So a manifest can say which of the metrics tells how good a round is, as in
//! `best = "lowest loss"`. The state of the best round then has a place of its
//! own, where no later round replaces it. With `patience = 10`, the training also
//! ends once ten rounds in a row were no better.

use std::fmt;
use std::path::Path;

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

/// How a training looks for its best round, and how far it has got. Whoever does its
/// rounds needs nothing else to know when to stop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Search {
    goal: Goal,
    /// After how many rounds in a row that are no better the training ends, if it does
    /// not have to do all of them.
    patience: Option<u32>,
    /// The first round that counts for this.
    since: u32,
    best: Option<BestRound>,
}

/// What a round that is over means for those that follow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outlook {
    GoesOn,
    /// The training does not get better any more, so it has come to its end.
    Ends,
    /// What the round has left is of no use.
    HasGoneWrong,
}

/// Compares a round that is over with the best one so far, and keeps its state if
/// it is better. Returns what to add to "round 3 is done".
pub fn compare(job: &Job, results: &ResultsFolder, round: u32, state: &UnitFile) -> Result<String> {
    let Some(mut search) = Search::of(job) else { return Ok(String::new()) };
    // If our owner has deleted the best state, the search starts over.
    search.best = search.best.filter(|_| results.has_best(state));
    let news = search.compare(job, round);
    if let Some(best) = search.best.filter(|best| best.round == round) {
        results.save_best(&best, state)?;
        job.progress.show_best(best);
    }
    Ok(news)
}

/// Says why a training ends after these rounds although it has more to do, if it does.
/// Fails if nobody can tell whether it gets better.
pub fn reason_to_end(job: &Job, done: u32) -> Result<Option<String>> {
    let search = Search::of(job).filter(|search| search.is_out_of_patience(done));
    let Some(search) = search else { return Ok(None) };
    let in_vain = search.rounds_in_vain(done);
    let Some(best) = search.best else {
        bail!(
            "after {} there still is no number called \"{}\" among the metrics, so nobody can \
             tell whether this training gets better: correct \"best\" in {}, or the script",
            count(done, "round"),
            search.goal.name,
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
    let Some(search) = Search::of(job) else { return Ok(()) };
    // A number that is missing says nothing about the network.
    let value = metrics::average(job, round, &search.goal.name).unwrap_or_default();
    ensure!(
        !search.has_gone_wrong(value),
        "the training has gone wrong, because the {} of round {round} is {}. This round does not \
         count, and what it has left is in {}. With the same scripts it would happen again, so \
         change something before you go on",
        search.goal.name,
        Value::Number(value),
        saving::folder_of_round(&job.results, round).display()
    );
    Ok(())
}

impl Search {
    /// Missing if the job does not say what makes a round better than the others.
    pub fn of(job: &Job) -> Option<Search> {
        Some(Search {
            goal: job.manifest.best()?.clone(),
            patience: job.manifest.patience(),
            // When our owner resumes a job, the count starts again.
            since: job.resumed_at,
            best: job.progress.report().best.clone(),
        })
    }

    /// Takes note of a round, and of the file with its metrics if it has left one. Returns
    /// whether the training goes on.
    pub fn outlook_after(&mut self, round: u32, metrics: Option<&Path>) -> Outlook {
        // A number that is missing says nothing about the network.
        let value = metrics.and_then(|file| metrics::number_in(file, &self.goal.name));
        if let Some(value) = value {
            self.hear(round, value);
        }
        if self.has_gone_wrong(value.unwrap_or_default()) {
            return Outlook::HasGoneWrong;
        }
        match self.is_out_of_patience(round + 1) {
            false => Outlook::GoesOn,
            true if self.best.is_some() => Outlook::Ends,
            // Nobody can tell whether it has got better at all.
            true => Outlook::HasGoneWrong,
        }
    }

    /// Takes note of a round whose metrics are in the folder of the job. Returns what to add
    /// to "round 3 is done".
    pub fn compare(&mut self, job: &Job, round: u32) -> String {
        let name = self.goal.name.clone();
        match metrics::average(job, round, &name) {
            Ok(value) if self.hear(round, value) => {
                format!(", and it is the best so far: {name} is {}", Value::Number(value))
            }
            Ok(value) if value.is_finite() => self.warning(round, job.manifest.rounds()),
            Ok(value) => {
                let value = Value::Number(value);
                format!(", but it cannot be the best, because its {name} is {value}")
            }
            // The network may be fine all the same, so this is no reason to stop.
            Err(reason) => format!(", but it cannot be the best, because {reason}"),
        }
    }

    pub fn best(&self) -> Option<&BestRound> {
        self.best.as_ref()
    }

    /// Takes note of what a round has left. Returns whether it is the best so far.
    fn hear(&mut self, round: u32, value: f64) -> bool {
        let is_better_than = |best: &BestRound| self.goal.prefers(value, best.value);
        let is_better = value.is_finite() && self.best.as_ref().is_none_or(is_better_than);
        if is_better {
            self.best = Some(BestRound { round, goal: self.goal.clone(), value });
        }
        is_better
    }

    /// How many of the last rounds were no better than one before them.
    fn rounds_in_vain(&self, done: u32) -> u32 {
        let after_the_best = self.best.as_ref().map_or(0, |best| best.round.saturating_add(1));
        let first = after_the_best.max(self.since);
        done.saturating_sub(first)
    }

    /// Whether the training ends after these rounds, because the last were no better.
    fn is_out_of_patience(&self, done: u32) -> bool {
        self.patience.is_some_and(|patience| self.rounds_in_vain(done) >= patience)
    }

    /// Whether a training that has to get better has left something like NaN.
    fn has_gone_wrong(&self, value: f64) -> bool {
        self.patience.is_some() && !value.is_finite()
    }

    /// What to add if a round was no better than the best, and a few more of them would
    /// be the end of the training.
    fn warning(&self, round: u32, rounds: u32) -> String {
        let done = round + 1;
        let (Some(patience), Some(best)) = (self.patience, &self.best) else {
            return String::new();
        };
        let left = patience.saturating_sub(self.rounds_in_vain(done));
        if best.round == round || left == 0 || left >= rounds.saturating_sub(done) {
            return String::new();
        }
        format!(
            ", but round {} was better: {left} more like this and the training ends",
            best.round
        )
    }
}

impl Goal {
    /// The one of the metrics that it is about.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn prefers(&self, one: f64, other: f64) -> bool {
        match self.order {
            Order::Lowest => one < other,
            Order::Highest => one > other,
        }
    }
}

impl BestRound {
    /// As in `loss is 0.0595`.
    pub fn in_words(&self) -> String {
        format!("{} is {}", self.goal.name, Value::Number(self.value))
    }
}

/// As in `round 3, whose loss is 0.0595`.
impl fmt::Display for BestRound {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(text, "round {}, whose {}", self.round, self.in_words())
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
    use std::fs;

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
        let in_vain = |best: Option<&BestRound>, since, done| {
            let (goal, patience, best) = (goal("lowest loss"), Some(10), best.cloned());
            Search { goal, patience, since, best }.rounds_in_vain(done)
        };
        assert_eq!(in_vain(Some(&round_3), 0, 4), 0, "the best was the last one");
        assert_eq!(in_vain(Some(&round_3), 0, 14), 10);
        assert_eq!(in_vain(Some(&round_3), 14, 14), 0);
        assert_eq!(in_vain(Some(&round_3), 14, 16), 2);
        assert_eq!(in_vain(None, 0, 5), 5, "no round could be compared");
        assert_eq!(in_vain(None, 5, 5), 0);
    }

    /// It has only the files of each round, not the job.
    #[test]
    fn whoever_does_the_rounds_knows_when_to_stop() {
        use Outlook::{Ends, GoesOn, HasGoneWrong};
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("metrics.json");
        let outlook = |patience, losses: &[&str]| -> Vec<Outlook> {
            let mut search = Search { goal: goal("lowest loss"), patience, since: 0, best: None };
            let mut hear = |(round, loss): (u32, &&str)| {
                fs::write(&file, format!("{{\"loss\": {loss}}}")).unwrap();
                let metrics = (!loss.is_empty()).then_some(file.as_path());
                search.outlook_after(round, metrics)
            };
            (0..).zip(losses).map(&mut hear).collect()
        };
        let losses = ["0.5", "0.4", "0.45", "0.6"];
        assert_eq!(outlook(Some(2), &losses), [GoesOn, GoesOn, GoesOn, Ends]);
        assert_eq!(outlook(Some(3), &losses), [GoesOn; 4]);
        assert_eq!(outlook(None, &losses), [GoesOn; 4], "it does all of its rounds");
        assert_eq!(outlook(Some(3), &["0.5", "NaN"]), [GoesOn, HasGoneWrong]);
        assert_eq!(outlook(None, &["0.5", "NaN"]), [GoesOn; 2], "nobody said that this matters");
        assert_eq!(outlook(Some(2), &["0.5", "", ""]), [GoesOn, GoesOn, Ends]);
        assert_eq!(outlook(Some(2), &["", ""]), [GoesOn, HasGoneWrong], "nothing was measured");
    }

    #[test]
    fn a_goal_says_which_of_two_values_is_better_and_the_first_wins_if_they_are_the_same() {
        let (lowest, highest) = (goal("lowest loss"), goal("highest loss"));
        assert!(lowest.prefers(0.1, 0.2) && !lowest.prefers(0.2, 0.1));
        assert!(highest.prefers(0.2, 0.1) && !highest.prefers(0.1, 0.2));
        assert!(!lowest.prefers(0.1, 0.1) && !highest.prefers(0.1, 0.1));
    }
}
