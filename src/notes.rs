//! What our owner writes about a job, to know months later why it is there.
//!
//! A note has a few words, and labels that several jobs may share. Our owner can search
//! for them, and for anything else that tells one job from another. A job with a note is
//! never forgotten to make room for newer ones, and `cleaning.rs` never touches the
//! results of one that is to be kept.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::job_settings;
use crate::jobs::Job;
use crate::text::for_the_terminal;

// Notes come back with every question about the jobs, so they have to be short.
const LONGEST_TEXT: usize = 500;
const LONGEST_LABEL: usize = 40;
const MOST_LABELS: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub text: String,
    pub labels: BTreeSet<String>,
    /// Whether its results must stay, whatever happens to the others.
    pub is_kept: bool,
}

/// What `mulo note` can change. Whatever is not mentioned stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Args)]
#[serde(default, deny_unknown_fields)]
pub struct NoteChanges {
    /// What to remember about the job. Write "" to delete it
    pub text: Option<String>,
    /// Add a label, such as "new data"
    #[arg(long, value_name = "LABEL")]
    pub label: Vec<String>,
    /// Take a label away
    #[arg(long, value_name = "LABEL")]
    pub no_label: Vec<String>,
    /// Never delete its results to free space
    #[arg(long, conflicts_with = "no_keep")]
    pub keep: bool,
    /// Let "mulo clean" delete its results again
    #[arg(long)]
    pub no_keep: bool,
}

impl Note {
    /// Whether our owner has written nothing at all.
    pub fn is_empty(&self) -> bool {
        *self == Note::default()
    }

    /// The same note after some changes. Fails if it gets too long.
    pub fn with(&self, changes: &NoteChanges) -> Result<Note> {
        let mut note = self.clone();
        if let Some(text) = &changes.text {
            note.text = on_one_line(text);
        }
        for label in &changes.no_label {
            note.labels.remove(&on_one_line(label));
        }
        let new = changes.label.iter().map(|label| on_one_line(label));
        note.labels.extend(new.filter(|label| !label.is_empty()));
        note.is_kept = (note.is_kept || changes.keep) && !changes.no_keep;

        let is_short = |text: &str, most| text.chars().count() <= most;
        ensure!(is_short(&note.text, LONGEST_TEXT), "a note has {LONGEST_TEXT} letters at most");
        for label in &note.labels {
            ensure!(
                is_short(label, LONGEST_LABEL),
                "\"{label}\" is too long for a label, which has {LONGEST_LABEL} letters at most"
            );
        }
        ensure!(note.labels.len() <= MOST_LABELS, "a job has {MOST_LABELS} labels at most");
        Ok(note)
    }

    /// Such as `deeper network [new data] [kept]`.
    pub fn in_words(&self) -> String {
        let labels = self.labels.iter().map(String::as_str);
        let labels = labels.chain(self.is_kept.then_some("kept"));
        let labels = labels.map(|label| format!("[{label}]"));
        let all = Some(self.text.clone()).filter(|text| !text.is_empty()).into_iter().chain(labels);
        all.collect::<Vec<_>>().join(" ")
    }
}

/// A list of jobs has one line for each note.
fn on_one_line(text: &str) -> String {
    for_the_terminal(&text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Whether all these words are somewhere in what tells a job from others. Without any
/// words, every job is found.
pub fn is_found(job: &Job, search: &str) -> bool {
    // The folders above are the same for most jobs, and would always be found.
    let places = job.path.iter().rev().take(2).map(|name| name.to_string_lossy().into_owned());
    let mut about = vec![
        format!("job {}", job.number),
        job.manifest.job.name.clone(),
        job_settings::describe(&job.manifest.settings),
        job.note().in_words(),
        job.describe(),
    ];
    about.extend(places);
    let about = about.join("\n").to_lowercase();
    search.to_lowercase().split_whitespace().all(|word| about.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::Options;
    use crate::jobs::tests::{TRAINING, manifest};

    fn changes(text: &str, labels: &[&str]) -> NoteChanges {
        let label = labels.iter().map(|label| label.to_string()).collect();
        NoteChanges { text: Some(text.into()), label, ..NoteChanges::default() }
    }

    #[test]
    fn what_is_not_mentioned_stays() {
        let note = Note::default().with(&changes("deeper\nnetwork", &["new data", " "])).unwrap();
        assert_eq!(note.in_words(), "deeper network [new data]");
        let keep = NoteChanges { keep: true, ..NoteChanges::default() };
        let kept = note.with(&keep).unwrap();
        assert_eq!(kept.in_words(), "deeper network [new data] [kept]");
        let less = NoteChanges {
            text: Some(String::new()),
            no_label: vec!["new data".into()],
            no_keep: true,
            ..NoteChanges::default()
        };
        assert!(kept.with(&less).unwrap().is_empty());
    }

    #[test]
    fn a_note_is_short_and_cannot_take_control_of_the_terminal() {
        let note = Note::default();
        assert!(note.with(&changes(&"a".repeat(LONGEST_TEXT + 1), &[])).is_err());
        assert!(note.with(&changes("", &[&"a".repeat(LONGEST_LABEL + 1)])).is_err());
        let many: Vec<String> = (0..=MOST_LABELS).map(|number| number.to_string()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(note.with(&changes("", &many)).is_err());
        let text = note.with(&changes("red \x1b[2J \u{202e}", &[])).unwrap().text;
        assert!(!text.contains(['\x1b', '\u{202e}']), "{text:?}");
    }

    #[test]
    fn a_job_is_found_by_all_that_tells_it_from_others() {
        let path = "/home/someone/digits/train.toml".into();
        let job = Job::new(12, path, manifest(TRAINING), "/results".into(), Options::default());
        job.write_note(Note::default().with(&changes("Deeper network", &["new data"])).unwrap());
        for search in ["", "job 12", "digits", "train.toml", "DEEPER", "data network", "new data"] {
            assert!(is_found(&job, search), "{search}");
        }
        for search in ["someone", "deeper pictures", "job 13"] {
            assert!(!is_found(&job, search), "{search}");
        }
    }
}
