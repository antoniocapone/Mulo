//! Counts such as `1 unit`, sizes such as `4GB`, times such as `15m` and hours
//! of the day such as `22-8`, written the way people do.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

const SIZE_UNITS: [(&str, u64); 5] =
    [("TB", 1 << 40), ("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10), ("B", 1)];

const TIME_UNITS: [(&str, u64); 3] = [("h", 3600), ("m", 60), ("s", 1)];

/// Writes `1 unit`, but `3 units`.
pub fn count(number: impl Into<u64>, thing: &str) -> String {
    let number = number.into();
    let ending = if number == 1 { "" } else { "s" };
    format!("{number} {thing}{ending}")
}

/// A number of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Size(pub u64);

/// A length of time, in whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeSpan(pub u64);

/// When something may happen: `always`, `never`, or in a part of every day such
/// as `22-8`, which goes from 22:00 to 8:00 of the next day.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Hours {
    #[default]
    Always,
    Never,
    Between {
        from: u32,
        to: u32,
    },
}

/// For how long a machine goes on with the training of someone who is away: a time such as
/// `24h`, or `never`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Alone {
    #[default]
    Never,
    For(TimeSpan),
}

impl Size {
    pub const fn gigabytes(count: u64) -> Size {
        Size(count << 30)
    }

    /// Says it as people do when they need not be exact, such as `330 MB` or
    /// `1.4 GB`: three digits at most.
    pub fn in_words(self) -> String {
        let in_units = SIZE_UNITS.map(|(name, unit)| (self.0 as f64 / unit as f64, name));
        let is_short = |(number, _): &(f64, &str)| *number < 999.5;
        let (number, name) = in_units.into_iter().rev().find(is_short).unwrap_or(in_units[0]);
        let number = if number < 9.95 { (number * 10.0).round() / 10.0 } else { number.round() };
        format!("{number} {name}")
    }
}

impl TimeSpan {
    pub const fn minutes(count: u64) -> TimeSpan {
        TimeSpan(count * 60)
    }

    pub fn as_duration(self) -> Duration {
        Duration::from_secs(self.0)
    }

    /// Says it as people do when they need not be exact, such as `15 minutes`.
    pub fn in_words(self) -> String {
        let (name, unit) = match self.0 {
            0..120 => ("second", 1.0),
            120..7200 => ("minute", 60.0),
            _ => ("hour", 3600.0),
        };
        count((self.0 as f64 / unit).round() as u64, name)
    }

    /// The same, for a time that is only a guess, such as `about 20 minutes`.
    pub fn roughly(self) -> String {
        let seconds = match self.0 {
            few @ 0..120 => few.max(1).next_multiple_of(10),
            many => many,
        };
        format!("about {}", TimeSpan(seconds).in_words())
    }
}

impl Hours {
    /// Whether the hour that starts at this time is one of these.
    pub fn include(self, hour: u32) -> bool {
        match self {
            Hours::Always => true,
            Hours::Never => false,
            Hours::Between { from, to } if from < to => (from..to).contains(&hour),
            Hours::Between { from, to } => hour >= from || hour < to,
        }
    }
}

impl FromStr for Size {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Size> {
        // Both "8GB" and "8G" are common, so the final B is optional.
        let text = text.trim().to_uppercase();
        let with_b = format!("{}B", text.trim_end_matches('B'));
        parse(&with_b, &SIZE_UNITS)
            .map(Size)
            .with_context(|| format!("\"{text}\" is not a size: write it like 512MB or 4GB"))
    }
}

impl FromStr for TimeSpan {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<TimeSpan> {
        parse(text.trim(), &TIME_UNITS)
            .map(TimeSpan)
            .with_context(|| format!("\"{text}\" is not a time: write it like 90s, 15m or 2h"))
    }
}

impl FromStr for Hours {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Hours> {
        let advice = || format!("\"{text}\" is not clear: write always, never, or hours like 22-8");
        match text.trim() {
            "always" => return Ok(Hours::Always),
            "never" => return Ok(Hours::Never),
            _ => {}
        }
        let (from, to) = text.split_once('-').with_context(advice)?;
        let from = from.trim().parse().with_context(advice)?;
        let to = to.trim().parse().with_context(advice)?;
        ensure!(from < 24 && to <= 24 && from != to, advice());
        Ok(Hours::Between { from, to })
    }
}

impl FromStr for Alone {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Alone> {
        match text.trim() {
            "never" => Ok(Alone::Never),
            time => time.parse().map(Alone::For).with_context(|| {
                format!("\"{text}\" is not clear: write never, or a time like 24h")
            }),
        }
    }
}

fn parse(text: &str, units: &[(&str, u64)]) -> Result<u64> {
    for (name, value) in units {
        if let Some(number) = text.strip_suffix(name) {
            let count: u64 = number.trim().parse()?;
            return count.checked_mul(*value).context("too large");
        }
    }
    bail!("the unit is missing")
}

impl fmt::Display for Size {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write_exactly(self.0, &SIZE_UNITS, formatter)
    }
}

impl fmt::Display for TimeSpan {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write_exactly(self.0, &TIME_UNITS, formatter)
    }
}

impl fmt::Display for Alone {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Alone::Never => write!(formatter, "never"),
            Alone::For(time) => write!(formatter, "{time}"),
        }
    }
}

impl fmt::Display for Hours {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Hours::Always => write!(formatter, "always"),
            Hours::Never => write!(formatter, "never"),
            Hours::Between { from, to } => write!(formatter, "{from}-{to}"),
        }
    }
}

/// Uses the largest unit that needs no decimals, so nothing is lost when the
/// text is read back.
fn write_exactly(value: u64, units: &[(&str, u64)], formatter: &mut fmt::Formatter) -> fmt::Result {
    let smallest = units[units.len() - 1];
    let (name, unit) = units
        .iter()
        .find(|(_, unit)| value >= *unit && value.is_multiple_of(*unit))
        .unwrap_or(&smallest);
    write!(formatter, "{}{name}", value / unit)
}

impl TryFrom<String> for Size {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<Size> {
        text.parse()
    }
}

impl TryFrom<String> for TimeSpan {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<TimeSpan> {
        text.parse()
    }
}

impl TryFrom<String> for Hours {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<Hours> {
        text.parse()
    }
}

impl TryFrom<String> for Alone {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<Alone> {
        text.parse()
    }
}

impl From<Alone> for String {
    fn from(alone: Alone) -> String {
        alone.to_string()
    }
}

impl From<Size> for String {
    fn from(size: Size) -> String {
        size.to_string()
    }
}

impl From<TimeSpan> for String {
    fn from(time: TimeSpan) -> String {
        time.to_string()
    }
}

impl From<Hours> for String {
    fn from(hours: Hours) -> String {
        hours.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_thing_is_singular() {
        assert_eq!(
            [0_u32, 1, 2].map(|number| count(number, "unit")),
            ["0 units", "1 unit", "2 units"]
        );
    }

    #[test]
    fn sizes_are_read_with_or_without_the_final_b() {
        assert_eq!("4GB".parse::<Size>().unwrap(), Size::gigabytes(4));
        assert_eq!("4g".parse::<Size>().unwrap(), Size::gigabytes(4));
        assert_eq!("300".parse::<Size>().unwrap(), Size(300));
    }

    #[test]
    fn what_is_written_is_read_back_unchanged() {
        for bytes in [0, 1, 1023, 1024, 1536, 5 << 30, (5 << 30) + 1] {
            assert_eq!(Size(bytes).to_string().parse::<Size>().unwrap(), Size(bytes));
        }
        for seconds in [0, 59, 60, 90, 3600, 5400] {
            let time = TimeSpan(seconds);
            assert_eq!(time.to_string().parse::<TimeSpan>().unwrap(), time);
        }
        for hours in ["always", "never", "22-8"] {
            assert_eq!(hours.parse::<Hours>().unwrap().to_string(), hours);
        }
        for alone in ["never", "24h"] {
            assert_eq!(alone.parse::<Alone>().unwrap().to_string(), alone);
        }
    }

    #[test]
    fn a_size_is_said_as_people_do() {
        let sizes = [
            (0, "0 B"),
            (999, "999 B"),
            (1000, "1 KB"),
            (512 << 10, "512 KB"),
            ((1 << 20) - 1, "1 MB"),
            (1450 << 10, "1.4 MB"),
            (99 << 20, "99 MB"),
            (330 << 20, "330 MB"),
            (1450 << 20, "1.4 GB"),
            (5000 << 40, "5000 TB"),
        ];
        for (bytes, expected) in sizes {
            assert_eq!(Size(bytes).in_words(), expected);
        }
    }

    /// Nobody can guess the single seconds.
    #[test]
    fn a_guess_is_said_roughly() {
        let times = [0, 1, 30, 31, 119, 120, 880, 7200];
        assert_eq!(
            times.map(|seconds| TimeSpan(seconds).roughly()),
            [
                "about 10 seconds",
                "about 10 seconds",
                "about 30 seconds",
                "about 40 seconds",
                "about 2 minutes",
                "about 2 minutes",
                "about 15 minutes",
                "about 2 hours",
            ]
        );
    }

    #[test]
    fn a_time_is_said_as_people_do() {
        let times = [0, 1, 119, 120, 880, 7199, 7200, 5 * 3600 - 600];
        assert_eq!(
            times.map(|seconds| TimeSpan(seconds).in_words()),
            [
                "0 seconds",
                "1 second",
                "119 seconds",
                "2 minutes",
                "15 minutes",
                "120 minutes",
                "2 hours",
                "5 hours"
            ]
        );
    }

    #[test]
    fn a_wrong_quantity_is_explained() {
        let error = "a lot".parse::<Size>().unwrap_err().to_string();
        assert!(error.contains("write it like"), "{error}");
        assert!("15".parse::<TimeSpan>().is_err());
        assert!("99999999999TB".parse::<Size>().is_err());
    }

    #[test]
    fn hours_may_go_past_midnight() {
        let included = |text: &str| -> Vec<u32> {
            let hours: Hours = text.parse().unwrap();
            (0..24).filter(|hour| hours.include(*hour)).collect()
        };
        assert_eq!(included("22-3"), [0, 1, 2, 22, 23]);
        assert_eq!(included("9-12"), [9, 10, 11]);
        assert_eq!(included("22-0"), [22, 23]);
        assert_eq!((included("always").len(), included("never").len()), (24, 0));
        for wrong in ["22", "8-8", "20-25", "24-8", "-1-5", "now"] {
            assert!(wrong.parse::<Hours>().is_err(), "{wrong}");
        }
    }
}
