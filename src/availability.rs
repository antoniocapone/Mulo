//! Whether others may use a machine now, and until when.
//!
//! Its owner lends it in some hours of the day, and can also take it back at a
//! given time. Whoever is using it then has to stop, so it helps to know that
//! time in advance.

use std::time::Duration;

use chrono::{DateTime, DurationRound, Local, TimeDelta, Timelike};

use crate::quantity::Hours;

/// The clock may jump, for example when a computer wakes up after a night, and
/// a program that sleeps until a given time would not notice.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    /// Others may use the machine, with no end in sight.
    Always,
    Until(DateTime<Local>),
    NotNow,
}

impl Availability {
    /// How a machine is lent at this time. After `stop_at` it belongs to its
    /// owner alone, whatever the hours say.
    pub fn at(
        now: DateTime<Local>,
        hours: Hours,
        stop_at: Option<DateTime<Local>>,
    ) -> Availability {
        let is_taken_back = stop_at.is_some_and(|time| time <= now);
        if is_taken_back || !hours.include(now.hour()) {
            return Availability::NotNow;
        }
        let end = end_of(hours, now).into_iter().chain(stop_at).min();
        end.map_or(Availability::Always, Availability::Until)
    }

    /// How long to wait before looking at the clock again.
    pub fn time_to_look_again(self) -> Duration {
        match self {
            Availability::Until(end) => {
                let time_left = (end - Local::now()).to_std().unwrap_or_default();
                time_left.min(TIME_BETWEEN_LOOKS)
            }
            _ => TIME_BETWEEN_LOOKS,
        }
    }
}

/// When the hours that have already begun end. Those of the whole day never do.
fn end_of(hours: Hours, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let this_hour = now.duration_trunc(TimeDelta::hours(1)).ok()?;
    let next_hours = (1..=24).map(|count| this_hour + TimeDelta::hours(count));
    next_hours.into_iter().find(|time| !hours.include(time.hour()))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    /// A time on a day when no clock is put forward or back.
    fn at(hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 25, hour, minute, 0).unwrap()
    }

    fn tomorrow_at(hour: u32) -> DateTime<Local> {
        at(hour, 0) + TimeDelta::days(1)
    }

    #[test]
    fn the_end_of_the_hours_is_known_from_the_beginning() {
        let when = |now, hours: &str| Availability::at(now, hours.parse().unwrap(), None);
        assert_eq!(when(at(22, 0), "22-8"), Availability::Until(tomorrow_at(8)));
        assert_eq!(when(at(7, 59), "22-8"), Availability::Until(at(8, 0)));
        assert_eq!(when(at(8, 0), "22-8"), Availability::NotNow);
        assert_eq!(when(at(23, 30), "22-0"), Availability::Until(tomorrow_at(0)));
        assert_eq!(when(at(12, 0), "never"), Availability::NotNow);
        for whole_day in ["always", "0-24"] {
            assert_eq!(when(at(12, 0), whole_day), Availability::Always, "{whole_day}");
        }
    }

    #[test]
    fn the_owner_can_take_the_machine_back_before_its_hours_end() {
        let when = |now, stop_at| Availability::at(now, "22-8".parse().unwrap(), Some(stop_at));
        assert_eq!(when(at(23, 0), at(23, 30)), Availability::Until(at(23, 30)));
        assert_eq!(when(at(23, 30), at(23, 30)), Availability::NotNow);
        // Its hours begin again the next evening, but it is not lent again.
        assert_eq!(when(tomorrow_at(22), at(23, 30)), Availability::NotNow);
        // Taking it back later than the hours end changes nothing for tonight.
        assert_eq!(when(at(7, 55), at(8, 5)), Availability::Until(at(8, 0)));
    }
}
