//! Sizes such as `4GB` and times such as `15m`, written the way people do.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const SIZE_UNITS: [(&str, u64); 5] =
    [("TB", 1 << 40), ("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10), ("B", 1)];

const TIME_UNITS: [(&str, u64); 3] = [("h", 3600), ("m", 60), ("s", 1)];

/// A number of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Size(pub u64);

/// A length of time, in whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeSpan(pub u64);

impl Size {
    pub const fn gigabytes(count: u64) -> Size {
        Size(count << 30)
    }
}

impl TimeSpan {
    pub const fn minutes(count: u64) -> TimeSpan {
        TimeSpan(count * 60)
    }

    pub fn as_duration(self) -> Duration {
        Duration::from_secs(self.0)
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

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn a_wrong_quantity_is_explained() {
        let error = "a lot".parse::<Size>().unwrap_err().to_string();
        assert!(error.contains("write it like"), "{error}");
        assert!("15".parse::<TimeSpan>().is_err());
        assert!("99999999999TB".parse::<Size>().is_err());
    }
}
