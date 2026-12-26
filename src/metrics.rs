//! How good the results of a job are, in the numbers that its own script gives.
//!
//! A unit may leave a file `metrics.json` among its results, such as
//! `{"loss": 0.12}`. This module puts those of all units in one table, for the
//! terminal and for the page. A job without metrics is as good as any other.

use std::fmt;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value as Json;

use crate::job::Work;
use crate::jobs::Job;
use crate::progress::{Report, UnitState};
use crate::saving;
use crate::text::printable;

const FILE: &str = "metrics.json";
// Other machines have written these files, so they may be absurd. Nobody reads
// more than this anyway.
const LARGEST_FILE: u64 = 64 << 10;
const MOST_NAMES: usize = 50;
const MOST_UNITS: usize = 10_000;
const LONGEST_TEXT: usize = 60;
/// The page wants to know every second whether a job has metrics. If these units
/// have none, probably no other has.
const UNITS_TO_LOOK_AT: usize = 10;

/// One row for each unit that is done, and one column for each name.
#[derive(Debug, PartialEq, Serialize)]
pub struct Table {
    /// In the order in which the script writes them.
    pub names: Vec<String>,
    pub rows: Vec<Row>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Row {
    /// Missing if the units are independent.
    pub round: Option<u32>,
    pub unit: u32,
    /// One for each name. Missing if this unit did not leave it.
    pub values: Vec<Option<Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Value {
    Number(f64),
    Text(String),
}

/// What one unit has left, in its own order.
type Metrics = IndexMap<String, Value>;

/// Whether a job has left any metrics so far.
pub fn are_there(job: &Job) -> bool {
    let report = job.progress.report();
    units_done(job, &report)
        .take(UNITS_TO_LOOK_AT)
        .any(|(round, unit)| saving::folder_of(&job.results, round, unit).join(FILE).exists())
}

/// Reads the metrics of all units that are done, one round after the other.
pub fn read(job: &Job) -> Table {
    let units: Vec<_> = units_done(job, &job.progress.report()).take(MOST_UNITS).collect();
    let mut names: Vec<String> = Vec::new();
    let mut found = Vec::new();
    for (round, unit) in units {
        let file = saving::folder_of(&job.results, round, unit).join(FILE);
        let Ok(metrics) = read_file(&file) else { continue };
        for name in metrics.keys() {
            if names.len() < MOST_NAMES && !names.contains(name) {
                names.push(name.clone());
            }
        }
        found.push((round, unit, metrics));
    }
    let row = |(round, unit, mut metrics): (_, _, Metrics)| {
        let values = names.iter().map(|name| metrics.swap_remove(name)).collect();
        Row { round, unit, values }
    };
    let rows = found.into_iter().map(row).collect();
    Table { names, rows }
}

/// The average of one of the metrics over the units of a round. Fails if some of
/// them have no such number, or if there is no average.
pub fn average(job: &Job, round: u32, name: &str) -> Result<f64> {
    let units = job.progress.report().rounds.get(round as usize).map_or(0, Vec::len) as u32;
    let mut sum = 0.0;
    for unit in 0..units {
        let file = saving::folder_of(&job.results, Some(round), unit).join(FILE);
        let metrics = read_file(&file).unwrap_or_default();
        let Some(Value::Number(number)) = metrics.get(name) else {
            let all = metrics.iter().map(|(name, value)| format!("{name} {value}"));
            let all = match all.collect::<Vec<_>>().join(", ") {
                none if none.is_empty() => "it has no metrics".to_owned(),
                all => format!("its metrics are {all}"),
            };
            bail!("unit {unit} has left no number called \"{name}\": {all}");
        };
        sum += number;
    }
    let average = sum / f64::from(units);
    ensure!(average.is_finite(), "the average of \"{name}\" is not a number");
    Ok(average)
}

/// The round and the number of each of these units. The round is missing if the
/// units are independent.
fn units_done(job: &Job, report: &Report) -> impl Iterator<Item = (Option<u32>, u32)> {
    let has_rounds = matches!(job.manifest.work, Work::Rounds { .. });
    (0..).zip(&report.rounds).flat_map(move |(round, units)| {
        let done = (0..).zip(units).filter(|(_, state)| matches!(state, UnitState::DoneBy(_)));
        done.map(move |(unit, _)| (has_rounds.then_some(round), unit))
    })
}

fn read_file(file: &Path) -> Result<Metrics> {
    ensure!(fs::metadata(file)?.len() <= LARGEST_FILE, "it is too large");
    let text = quote_what_json_lacks(&fs::read_to_string(file)?);
    let all: IndexMap<String, Json> = serde_json::from_str(&text)?;
    let short = |text: &str| printable(text).chars().take(LONGEST_TEXT).collect();
    let simple = |(name, value): (String, Json)| {
        let value = match value {
            Json::Number(number) => Value::Number(number.as_f64()?),
            Json::String(text) => Value::Text(short(&text)),
            Json::Bool(answer) => Value::Text(answer.to_string()),
            // A list or a group does not fit in a table.
            Json::Null | Json::Array(_) | Json::Object(_) => return None,
        };
        Some((short(&name), value))
    };
    Ok(all.into_iter().filter_map(simple).collect())
}

/// A training that goes wrong gives numbers that are not numbers. Python writes
/// them as `NaN` and `Infinity`, which are not JSON. Between quotation marks they
/// can be read, as texts.
fn quote_what_json_lacks(text: &str) -> String {
    let mut is_quoted = false;
    let parts = text.split('"').map(|part| {
        let was_quoted = is_quoted;
        // A quotation mark after a backslash is part of the text. But a backslash
        // after another one is only a backslash.
        let backslashes = part.len() - part.trim_end_matches('\\').len();
        is_quoted = !was_quoted || backslashes % 2 == 1;
        if was_quoted {
            part.to_owned()
        } else {
            let part = part.replace("NaN", "\"nan\"").replace("-Infinity", "\"-inf\"");
            part.replace("Infinity", "\"inf\"")
        }
    });
    parts.collect::<Vec<_>>().join("\"")
}

/// The table as the terminal shows it. Fails if there is nothing in it.
pub fn describe(table: &Table) -> Result<Vec<String>> {
    let first = table.rows.first().context(
        "this job has left no metrics yet. Its script can write them to /out/metrics.json, for \
         example {\"loss\": 0.12}",
    )?;
    let numbers = if first.round.is_some() { "round unit" } else { "unit" };
    let titles = numbers.split(' ').chain(table.names.iter().map(String::as_str));
    let mut lines = vec![titles.map(str::to_owned).collect()];
    lines.extend(table.rows.iter().map(Row::cells));
    Ok(align(&lines))
}

/// Puts the cells of each column one under the other.
fn align(lines: &[Vec<String>]) -> Vec<String> {
    let length = |cell: &String| cell.chars().count();
    let width = |column: usize| lines.iter().map(|line| length(&line[column])).max();
    let widths: Vec<usize> = (0..lines[0].len()).filter_map(width).collect();
    let write = |line: &Vec<String>| {
        let cells = line.iter().zip(&widths).map(|(cell, width)| format!("{cell:>width$}"));
        cells.collect::<Vec<_>>().join("  ")
    };
    lines.iter().map(write).collect()
}

impl Row {
    fn cells(&self) -> Vec<String> {
        let numbers = self.round.into_iter().chain([self.unit]).map(|number| number.to_string());
        let write =
            |value: &Option<Value>| value.as_ref().map_or_else(String::new, Value::to_string);
        numbers.chain(self.values.iter().map(write)).collect()
    }
}

/// Four digits are enough to compare. The page does the same, in page/draw.js.
impl fmt::Display for Value {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        let number = match self {
            Value::Text(words) => return write!(text, "{words}"),
            Value::Number(number) => *number,
        };
        let short: f64 = format!("{number:.3e}").parse().expect("this is how numbers are written");
        let size = short.abs();
        if size != 0.0 && !(0.0001..1e9).contains(&size) {
            write!(text, "{short:e}")
        } else if size >= 1000.0 {
            // This may count something, so all of it matters.
            write!(text, "{number:.0}")
        } else {
            write!(text, "{short}")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::jobs::tests::{INDEPENDENT, TRAINING, manifest};
    use crate::round::tests::someone;

    struct Setting {
        _folder: TempDir,
        job: Job,
    }

    /// A job without results.
    fn setting(work: &str) -> Setting {
        let folder = tempfile::tempdir().unwrap();
        let (path, results) = (folder.path().join("job.toml"), folder.path().join("results"));
        let job = Job::new(1, path, manifest(work), results, BTreeSet::new());
        Setting { _folder: folder, job }
    }

    /// Leaves this among the results of a unit.
    fn leave(folder: &Path, content: &str) {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join(FILE), content).unwrap();
    }

    /// What is read from a file with this content.
    fn read_text(content: &str) -> Result<Vec<(String, Value)>> {
        let folder = tempfile::tempdir().unwrap();
        leave(folder.path(), content);
        Ok(read_file(&folder.path().join(FILE))?.into_iter().collect())
    }

    fn number(value: f64) -> Value {
        Value::Number(value)
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    #[test]
    fn every_unit_that_is_done_has_a_row() {
        let Setting { job, .. } = &setting(INDEPENDENT);
        let (done, running) = (UnitState::DoneBy(someone(1)), UnitState::RunningOn(someone(1)));
        job.progress.show_units(0, vec![done, running, done, done]);
        assert!(!are_there(job));

        leave(&job.results.join("unit-0"), r#"{"steps": 9, "loss": 0.5}"#);
        leave(&job.results.join("unit-1"), r#"{"left by": "an interrupted attempt"}"#);
        leave(&job.results.join("unit-2"), r#"{"loss": 0.25, "best": true}"#);
        assert!(are_there(job));
        let row = |unit, values| Row { round: None, unit, values };
        let rows = vec![
            row(0, vec![Some(number(9.0)), Some(number(0.5)), None]),
            row(2, vec![None, Some(number(0.25)), Some(text("true"))]),
        ];
        let names = ["steps", "loss", "best"].map(String::from).into();
        assert_eq!(read(job), Table { names, rows });
    }

    #[test]
    fn the_rounds_of_a_training_come_one_after_the_other() {
        let Setting { job, .. } = &setting(TRAINING);
        let done = UnitState::DoneBy(someone(1));
        job.progress.show_units(0, vec![done, done]);
        job.progress.show_units(1, vec![UnitState::ToDo, done]);
        leave(&job.results.join("round-0/unit-0"), r#"{"loss": 0.5}"#);
        leave(&job.results.join("round-0/unit-1"), r#"{"loss": NaN}"#);
        leave(&job.results.join("round-1/unit-1"), r#"{"accuracy": 0.75}"#);
        let rows = json!([
            {"round": 0, "unit": 0, "values": [0.5, null]},
            {"round": 0, "unit": 1, "values": ["nan", null]},
            {"round": 1, "unit": 1, "values": [null, 0.75]},
        ]);
        let table = serde_json::to_value(read(job)).unwrap();
        assert_eq!(table, json!({"names": ["loss", "accuracy"], "rows": rows}));
    }

    #[test]
    fn a_round_is_as_good_as_its_units_on_average() {
        let Setting { job, .. } = &setting(TRAINING);
        let done = UnitState::DoneBy(someone(1));
        job.progress.show_units(0, vec![done, done]);
        let [one, other] = ["unit-0", "unit-1"].map(|unit| job.results.join("round-0").join(unit));
        leave(&one, r#"{"loss": 0.5, "note": "fine"}"#);
        leave(&other, r#"{"loss": 0.25, "note": "fine"}"#);
        assert_eq!(average(job, 0, "loss").unwrap(), 0.375);

        let reason_for = |name| average(job, 0, name).unwrap_err().to_string();
        let expected =
            "unit 0 has left no number called \"los\": its metrics are loss 0.5, note fine";
        assert_eq!(reason_for("los"), expected);
        assert!(reason_for("note").contains("no number called \"note\""));
        leave(&other, r#"{"loss": NaN}"#);
        assert!(reason_for("loss").contains("unit 1 has left no number called \"loss\""));
        fs::remove_dir_all(&other).unwrap();
        assert!(reason_for("loss").ends_with("it has no metrics"));
    }

    /// The diary could not write them down, and no other round would be better.
    #[test]
    fn numbers_too_large_to_be_added_have_no_average() {
        let Setting { job, .. } = &setting(TRAINING);
        job.progress.show_units(0, vec![UnitState::DoneBy(someone(1)); 2]);
        for unit in ["unit-0", "unit-1"] {
            leave(&job.results.join("round-0").join(unit), r#"{"score": 1.7e308}"#);
        }
        let error = average(job, 0, "score").unwrap_err().to_string();
        assert_eq!(error, "the average of \"score\" is not a number");
        assert!(average(job, 1, "score").is_err(), "this round has no units");
    }

    #[test]
    fn numbers_that_python_writes_but_json_lacks_become_texts() {
        let metrics = read_text(r#"{"loss": NaN, "best": -Infinity, "worst":Infinity}"#).unwrap();
        let expected = [("loss", "nan"), ("best", "-inf"), ("worst", "inf")];
        assert_eq!(metrics, expected.map(|(name, value)| (name.to_owned(), text(value))));

        let metrics = read_text(r#"{"\"NaN\" \\": NaN, "note": "NaN, not Infinity"}"#).unwrap();
        let expected = [(r#""NaN" \"#, "nan"), ("note", "NaN, not Infinity")];
        assert_eq!(metrics, expected.map(|(name, value)| (name.to_owned(), text(value))));
    }

    #[test]
    fn only_what_fits_in_a_table_is_read() {
        let metrics = r#"{"curve": [1, 2], "all": {"loss": 1}, "none": null, "loss": 1}"#;
        assert_eq!(read_text(metrics).unwrap(), [("loss".into(), number(1.0))]);
    }

    #[test]
    fn an_absurd_file_does_no_harm() {
        let too_large = format!(r#"{{"loss": 0.5, "note": "{}"}}"#, "x".repeat(100_000));
        for absurd in ["", "loss 0.5", "[0.5]", too_large.as_str()] {
            assert!(read_text(absurd).is_err());
        }
        let long = "x".repeat(1000);
        let metrics = read_text(&format!(r#"{{"{long}": "\u001b[31m{long}"}}"#)).unwrap();
        assert_eq!(metrics, [("x".repeat(LONGEST_TEXT), text(&"x".repeat(LONGEST_TEXT)))]);

        let Setting { job, .. } = &setting(INDEPENDENT);
        job.progress.show_units(0, vec![UnitState::DoneBy(someone(1))]);
        let names = (0..2 * MOST_NAMES).map(|name| format!(r#""{name}": 0"#));
        let names = names.collect::<Vec<_>>().join(", ");
        leave(&job.results.join("unit-0"), &format!("{{{names}}}"));
        let table = read(job);
        assert_eq!((table.names.len(), table.rows[0].values.len()), (MOST_NAMES, MOST_NAMES));
    }

    #[test]
    fn numbers_are_short_but_can_still_be_compared() {
        for (value, written) in [
            (0.0, "0"),
            (12.0, "12"),
            (0.1 + 0.2, "0.3"),
            (-0.123_456, "-0.1235"),
            (0.000_123_41, "0.0001234"),
            (0.000_012_341, "1.234e-5"),
            (999.96, "1000"),
            (12_345.6, "12346"),
            (1_234_567.0, "1234567"),
            (1.234_56e12, "1.235e12"),
        ] {
            assert_eq!(number(value).to_string(), written);
        }
        assert_eq!(text("nan").to_string(), "nan");
    }

    #[test]
    fn the_terminal_shows_each_column_under_its_name() {
        let row = |round, unit, values| Row { round, unit, values };
        let names = vec!["loss".into(), "note".into()];
        let rows = vec![
            row(Some(0), 0, vec![Some(number(0.123_456)), None]),
            row(Some(10), 1, vec![Some(number(2.0)), Some(text("così"))]),
        ];
        let lines = describe(&Table { names: names.clone(), rows }).unwrap();
        let expected =
            ["round  unit    loss  note", "    0     0  0.1235      ", "   10     1       2  così"];
        assert_eq!(lines, expected);

        let rows = vec![row(None, 0, vec![Some(number(1.0)), None])];
        assert_eq!(describe(&Table { names, rows }).unwrap()[0], "unit  loss  note");
        let error = describe(&Table { names: vec![], rows: vec![] }).unwrap_err().to_string();
        assert!(error.contains("/out/metrics.json"), "{error}");
    }
}
