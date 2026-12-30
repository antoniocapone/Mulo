//! Whether others may use a machine now, and until when.
//!
//! Its owner lends it in some hours of the day, and can also take it back at a
//! given time, or unplug it. Whoever is using it then has to stop, so it helps to
//! know that time in advance.

use std::time::Duration;

use chrono::{DateTime, DurationRound, Local, TimeDelta, Timelike, Utc};

use crate::quantity::{Hours, TimeSpan};

/// With a longer one, a time such as 23:30 would not say on which day.
pub const LONGEST_NOTICE: TimeSpan = TimeSpan::minutes(24 * 60);
/// The clock may jump, for example when a computer wakes up after a night, and
/// a program that sleeps until a given time would not notice.
pub const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Availability {
    /// Others may use the machine, with no end in sight.
    #[default]
    Always,
    Until(DateTime<Local>),
    NotNow,
}

impl Availability {
    /// How a machine is lent at this time. After the first of these `ends` it
    /// belongs to its owner alone, whatever the hours say.
    pub fn at(
        now: DateTime<Local>,
        hours: Hours,
        ends: impl IntoIterator<Item = DateTime<Local>>,
    ) -> Availability {
        let end = ends.into_iter().chain(end_of(hours, now)).min();
        if end.is_some_and(|time| time <= now) || !hours.include(now.hour()) {
            return Availability::NotNow;
        }
        end.map_or(Availability::Always, Availability::Until)
    }

    /// For how long the machine is still lent. Missing if no end is in sight.
    pub fn time_left(self) -> Option<TimeSpan> {
        match self {
            Availability::Always => None,
            Availability::Until(end) => {
                let time_left = (end - Local::now()).to_std().unwrap_or_default();
                Some(TimeSpan(time_left.as_secs_f64().ceil() as u64))
            }
            Availability::NotNow => Some(TimeSpan(0)),
        }
    }

    /// The opposite: how a machine is lent if this is the time left.
    pub fn from_time_left(time_left: Option<TimeSpan>) -> Availability {
        match time_left {
            Some(TimeSpan(0)) => Availability::NotNow,
            Some(time) if time <= LONGEST_NOTICE => {
                Availability::Until(Local::now() + time.as_duration())
            }
            // An end so far away changes nothing for now.
            _ => Availability::Always,
        }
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

/// How long ago this was. If someone has set the clock back, it seems to be now.
pub fn time_since(time: DateTime<Utc>) -> Duration {
    (Utc::now() - time).to_std().unwrap_or_default()
}

/// Writes a time such as `23:30`. It is the nearest minute, because whoever has
/// heard "in ten minutes" from someone else may be a moment early.
pub fn on_the_clock(time: DateTime<Local>) -> String {
    let minute = time.duration_round(TimeDelta::minutes(1)).unwrap_or(time);
    minute.format("%H:%M").to_string()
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

    #[test]
    fn whoever_hears_the_time_left_knows_when_the_machine_is_taken_back() {
        for availability in [Availability::Always, Availability::NotNow] {
            assert_eq!(Availability::from_time_left(availability.time_left()), availability);
        }
        let end = Local::now() + TimeDelta::minutes(10);
        let Availability::Until(heard) =
            Availability::from_time_left(Availability::Until(end).time_left())
        else {
            panic!("it has an end");
        };
        assert!((heard - end).abs() < TimeDelta::seconds(2), "{end} became {heard}");
        // While it is lent, nobody hears that it is not.
        let last_moment = Availability::Until(Local::now() + TimeDelta::milliseconds(300));
        assert_eq!(last_moment.time_left(), Some(TimeSpan(1)));
    }

    #[test]
    fn an_end_that_is_too_far_away_does_not_count() {
        assert!(matches!(
            Availability::from_time_left(Some(LONGEST_NOTICE)),
            Availability::Until(_)
        ));
        for seconds in [LONGEST_NOTICE.0 + 1, u64::MAX] {
            assert_eq!(Availability::from_time_left(Some(TimeSpan(seconds))), Availability::Always);
        }
    }

    #[test]
    fn a_time_is_written_as_the_nearest_minute() {
        let almost = at(23, 30) - TimeDelta::milliseconds(700);
        for time in [almost, at(23, 30), at(23, 30) + TimeDelta::seconds(29)] {
            assert_eq!(on_the_clock(time), "23:30");
        }
        assert_eq!(on_the_clock(at(23, 59) + TimeDelta::seconds(45)), "00:00");
    }
}
