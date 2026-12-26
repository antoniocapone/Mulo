//! Writes down what a job says, in a file next to its results.
//!
//! The node only keeps the last lines in mind, while a long training says much
//! more. This file is for people: nothing in Mulo ever reads it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Local;

use crate::text::for_the_terminal;

/// Most lines come from other machines, which must not fill our disk.
const MOST_BYTES: usize = 100 << 20;
/// The first line of a text comes after the time, and the others are below it.
const NEXT_LINE: &str = "\n                     ";

pub struct Log {
    file: File,
    /// How much was written since it was opened.
    written: usize,
}

/// `results/NAME.log`, next to the folder `results/NAME`. It is not inside that
/// folder, because another job may take all that is there for its data.
pub fn place(results: &Path) -> PathBuf {
    let mut name = results.file_name().unwrap_or_default().to_owned();
    name.push(".log");
    results.with_file_name(name)
}

impl Log {
    /// Opens the log of the job with these results. If it is already there, what
    /// it says stays, and the title comes after it.
    pub fn open(results: &Path, title: &str) -> Result<Log> {
        let place = place(results);
        if let Some(folder) = place.parent() {
            fs::create_dir_all(folder)?;
        }
        let file = OpenOptions::new().append(true).create(true).open(&place);
        let file = file.with_context(|| format!("cannot open {}", place.display()))?;
        let mut log = Log { file, written: 0 };
        log.write(&format!("--- {title}"))?;
        Ok(log)
    }

    /// Adds something that the job says.
    pub fn add(&mut self, text: &str) -> io::Result<()> {
        let had_room = self.written < MOST_BYTES;
        self.written += text.len();
        if self.written < MOST_BYTES {
            self.write(text)
        } else if had_room {
            self.write("--- this log is too long, so the rest is left out")
        } else {
            Ok(())
        }
    }

    /// Adds how the job has ended.
    pub fn close(mut self, end: &str) -> io::Result<()> {
        self.write(&format!("--- {end}"))
    }

    fn write(&mut self, text: &str) -> io::Result<()> {
        let time = Local::now().format("%Y-%m-%d %H:%M:%S");
        let text = for_the_terminal(text).replace('\n', NEXT_LINE);
        self.file.write_all(format!("{time}  {text}\n").as_bytes())
    }
}

#[cfg(test)]
pub mod tests {
    use chrono::NaiveDateTime;

    use super::*;

    /// Whatever is written there fails.
    pub fn log_on_a_full_disk() -> Log {
        Log { file: File::options().write(true).open("/dev/full").unwrap(), written: 0 }
    }

    /// What a log says, without the times at the beginning of its lines.
    fn read(results: &Path) -> Vec<String> {
        let text = fs::read_to_string(place(results)).unwrap();
        let without_time = |line: &str| {
            let (time, text) = line.split_at(21);
            let is_time = NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M:%S  ").is_ok();
            assert!(is_time || time.trim().is_empty(), "{line}");
            text.to_owned()
        };
        text.lines().map(without_time).collect()
    }

    #[test]
    fn a_log_is_next_to_the_results_and_called_like_them() {
        for (results, log) in [("/a/results/job", "/a/results/job.log"), ("/a/v1.2", "/a/v1.2.log")]
        {
            assert_eq!(place(Path::new(results)), Path::new(log));
        }
    }

    #[test]
    fn a_new_attempt_goes_on_after_the_earlier_ones() {
        let folder = tempfile::tempdir().unwrap();
        let results = folder.path().join("results/job");
        let mut log = Log::open(&results, "job 1").unwrap();
        log.add("no luck, after printing:\nhello\nbye").unwrap();
        log.close("failed: no luck").unwrap();
        // This one is interrupted before its end.
        Log::open(&results, "job 2").unwrap().add("better").unwrap();

        let all = ["--- job 1", "no luck, after printing:", "hello", "bye"];
        let all = [&all[..], &["--- failed: no luck", "--- job 2", "better"]].concat();
        assert_eq!(read(&results), all);
        assert!(!results.exists(), "the folder of the results belongs to someone else");
    }

    #[test]
    fn whoever_shows_a_log_in_a_terminal_stays_in_control_of_it() {
        let folder = tempfile::tempdir().unwrap();
        let results = folder.path().join("job");
        Log::open(&results, "job 1").unwrap().add("one\x1b[2J\r\x07").unwrap();
        assert_eq!(read(&results), ["--- job 1", "one[2J"]);
    }

    #[test]
    fn a_job_that_never_stops_talking_does_not_fill_the_disk() {
        let folder = tempfile::tempdir().unwrap();
        let results = folder.path().join("job");
        let mut log = Log::open(&results, "job 1").unwrap();
        log.written = MOST_BYTES - 10;
        for line in ["12345", "123456789", "1", "2"] {
            log.add(line).unwrap();
        }
        log.close("done").unwrap();
        let end = ["12345", "--- this log is too long, so the rest is left out", "--- done"];
        assert_eq!(read(&results)[1..], end);
    }
}
