//! The settings of a job: numbers and words that its owner may want to change from one
//! attempt to the next, such as the learning rate.
//!
//! The manifest gives each of them a name and a value under `[settings]`, and `run` says
//! where the values go, as in `"{learning_rate}"`. So nobody has to change a file to try
//! another value, or several of them with a single command.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

/// Whoever wants more has probably made a mistake: with three values for each of four
/// settings there are 81 trainings already.
const MOST_ATTEMPTS_AT_ONCE: usize = 20;

/// The value of each setting, by its name.
pub type JobSettings = BTreeMap<String, Setting>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Setting {
    Answer(bool),
    Whole(i64),
    Number(f64),
    Text(String),
}

/// How the script gets it.
impl fmt::Display for Setting {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Setting::Answer(answer) => write!(text, "{answer}"),
            Setting::Whole(number) => write!(text, "{number}"),
            Setting::Number(number) => write!(text, "{number}"),
            Setting::Text(words) => write!(text, "{words}"),
        }
    }
}

/// Puts the settings in a command, wherever it has their names between curly brackets.
/// Anything else between brackets stays as it is.
pub fn fill_in(command: &[String], settings: &JobSettings) -> Vec<String> {
    command.iter().map(|word| fill_in_word(word, settings)).collect()
}

fn fill_in_word(word: &str, settings: &JobSettings) -> String {
    // The values may have brackets too, and these mean nothing. So this goes through the
    // word only once.
    let (mut filled, mut rest) = (String::new(), word);
    while let Some(start) = rest.find('{') {
        let (before, from_bracket) = rest.split_at(start);
        filled.push_str(before);
        let named = settings.iter().find_map(|(name, value)| {
            let after = from_bracket[1..].strip_prefix(name.as_str())?.strip_prefix('}')?;
            Some((value, after))
        });
        rest = match named {
            Some((value, after)) => {
                filled.push_str(&value.to_string());
                after
            }
            None => {
                filled.push('{');
                &from_bracket[1..]
            }
        };
    }
    filled + rest
}

/// Fails if a setting has a name that nobody could write in a command, or if the command
/// does not use it. Then changing it would change nothing, and its owner would not know.
pub fn check(command: &[String], settings: &JobSettings) -> Result<()> {
    for name in settings.keys() {
        let is_fine = |letter: char| letter.is_ascii_alphanumeric() || "_-".contains(letter);
        ensure!(
            !name.is_empty() && name.chars().all(is_fine),
            "the setting \"{name}\" must be named with letters, digits, \"_\" and \"-\""
        );
        let place = format!("{{{name}}}");
        ensure!(
            command.iter().any(|word| word.contains(&place)),
            "nothing uses the setting \"{name}\": write \"{place}\" where \"run\" needs it"
        );
    }
    Ok(())
}

/// Changes some of the settings of a job. Fails if it does not have them.
pub fn change(settings: &mut JobSettings, chosen: &JobSettings) -> Result<()> {
    for (name, value) in chosen {
        let known = settings.keys().cloned().collect::<Vec<_>>().join(", ");
        let Some(setting) = settings.get_mut(name) else {
            ensure!(
                !known.is_empty(),
                "the manifest has no settings: add \"{name}\" to [settings]"
            );
            bail!("the manifest has no setting called \"{name}\", only {known}");
        };
        *setting = value.clone();
    }
    Ok(())
}

/// Works out the settings of each job to send. `set` has the same value for all of them, as
/// in `learning_rate=0.01`. `tried` has several, as in `learning_rate=0.01,0.03`, and every
/// combination gets a job.
pub fn combine(set: &[String], tried: &[String]) -> Result<Vec<JobSettings>> {
    let mut names = Vec::new();
    let mut read = |text: &str| {
        let example = "write it like learning_rate=0.01";
        let (name, value) =
            text.split_once('=').with_context(|| format!("\"{text}\": {example}"))?;
        let (name, value) = (name.trim().to_owned(), value.trim().to_owned());
        ensure!(!names.contains(&name), "\"{name}\" is there twice");
        names.push(name.clone());
        anyhow::Ok((name, value))
    };
    let mut all = vec![JobSettings::new()];
    for text in set {
        let (name, value) = read(text)?;
        all[0].insert(name, Setting::from(&*value));
    }
    for text in tried {
        let (name, values) = read(text)?;
        let values: Vec<&str> = values.split(',').map(str::trim).collect();
        ensure!(values.iter().all(|value| !value.is_empty()), "\"{text}\" has an empty value");
        let number = all.len() * values.len();
        ensure!(
            number <= MOST_ATTEMPTS_AT_ONCE,
            "these are more than {MOST_ATTEMPTS_AT_ONCE} jobs: try fewer values at a time"
        );
        let with_each = |settings: JobSettings| {
            let with = |value: &&str| {
                let mut settings = settings.clone();
                settings.insert(name.clone(), Setting::from(*value));
                settings
            };
            values.iter().map(with).collect::<Vec<_>>()
        };
        all = all.into_iter().flat_map(with_each).collect();
    }
    Ok(all)
}

/// Such as `learning_rate 0.01, seed 3`.
pub fn describe(settings: &JobSettings) -> String {
    let all = settings.iter().map(|(name, value)| format!("{name} {value}"));
    all.collect::<Vec<_>>().join(", ")
}

/// What our owner writes in a command or on the page.
impl From<&str> for Setting {
    fn from(text: &str) -> Setting {
        let number = text.parse().ok().filter(|number: &f64| number.is_finite());
        match (text.parse(), text.parse::<i64>()) {
            (Ok(answer), _) => Setting::Answer(answer),
            // In "007" the zeros may matter.
            (_, Ok(whole)) if whole.to_string() == text => Setting::Whole(whole),
            (_, Err(_)) if number.is_some() => Setting::Number(number.unwrap_or_default()),
            _ => Setting::Text(text.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(all: &[&str]) -> Vec<String> {
        all.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn a_command_gets_the_settings_that_it_names() {
        let settings = combine(&texts(&["rate=1e-5", "seed=007", "a=3", "note={seed}"]), &[]);
        let command = texts(&["--rate={rate}", "{seed}{a}", "{\"a\": 1}", "{b} {", "{note}"]);
        let filled = fill_in(&command, &settings.unwrap()[0]);
        assert_eq!(filled, ["--rate=0.00001", "0073", "{\"a\": 1}", "{b} {", "{seed}"]);
    }

    #[test]
    fn a_setting_that_the_command_does_not_use_is_a_mistake() {
        let settings = &combine(&texts(&["rate=1"]), &[]).unwrap()[0];
        check(&texts(&["--rate={rate}"]), settings).unwrap();
        let error = check(&texts(&["--rate", "rate"]), settings).unwrap_err().to_string();
        assert!(error.contains("nothing uses the setting \"rate\""), "{error}");
        let odd = &combine(&texts(&["a b=1"]), &[]).unwrap()[0];
        assert!(check(&texts(&["{a b}"]), odd).is_err());
    }

    #[test]
    fn every_combination_gets_a_job() {
        let all = combine(&texts(&["seed=3"]), &texts(&["rate=0.1,0.2", "size=8, 16"])).unwrap();
        let described: Vec<String> = all.iter().map(describe).collect();
        let expected = [
            "rate 0.1, seed 3, size 8",
            "rate 0.1, seed 3, size 16",
            "rate 0.2, seed 3, size 8",
            "rate 0.2, seed 3, size 16",
        ];
        assert_eq!(described, expected);
        assert_eq!(combine(&[], &[]).unwrap(), [JobSettings::new()]);
    }

    #[test]
    fn what_makes_no_sense_is_explained() {
        for (set, tried, reason) in [
            ("rate", "", "write it like"),
            ("rate=1", "rate=1,2", "is there twice"),
            ("", "rate=1,,2", "empty value"),
            ("", "rate=1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21", "more than 20"),
        ] {
            let all = |text: &str| {
                texts(&[text].into_iter().filter(|it| !it.is_empty()).collect::<Vec<_>>())
            };
            let error = combine(&all(set), &all(tried)).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
        let mut known = combine(&texts(&["rate=1"]), &[]).unwrap().remove(0);
        let unknown = combine(&texts(&["rat=2"]), &[]).unwrap().remove(0);
        let error = change(&mut known, &unknown).unwrap_err().to_string();
        assert_eq!(error, "the manifest has no setting called \"rat\", only rate");
    }
}
