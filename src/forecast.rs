//! Says when a job is going to end.
//!
//! Nobody can know this. But on the same machine the units of a job take about as
//! long as each other, and so do its rounds. This is enough to tell our owner
//! whether to wait, to go out for lunch, or to come back tomorrow.

use std::time::Duration;

use tokio::time::Instant;

/// How many rounds to look at. The machines may have changed since the earlier ones.
const LAST_ROUNDS: usize = 3;
/// With more units than this to do, it no longer matters who gets the last ones.
const UNITS_TO_DEAL: usize = 1000;

/// How long the rounds of a job take on the machines that it has now.
pub struct Rounds {
    times: Vec<Duration>,
    last_end: Instant,
}

/// A machine that is running a unit, or a part of a machine.
pub struct Place {
    /// When the unit has started.
    pub since: Instant,
    /// How long a unit takes there.
    pub time: Duration,
}

impl Rounds {
    /// The first of them has started at this moment.
    pub fn since(start: Instant) -> Rounds {
        Rounds { times: Vec::new(), last_end: start }
    }

    /// One of them is over. Returns when the last one is going to be, if this many
    /// are left.
    pub fn one_is_over(&mut self, left: u32) -> Instant {
        self.add([self.last_end.elapsed()], left)
    }

    /// The same for some that were over before we knew. Each has taken so long.
    pub fn add(&mut self, times: impl IntoIterator<Item = Duration>, left: u32) -> Instant {
        self.times.extend(times);
        self.last_end = Instant::now();
        self.last_end + left * self.usual_time()
    }

    /// The middle one of the last few. So one that has taken long, because its
    /// machine went away, does not count.
    fn usual_time(&self) -> Duration {
        let mut last: Vec<Duration> = self.times.iter().rev().take(LAST_ROUNDS).copied().collect();
        last.sort_unstable();
        last[(last.len() - 1) / 2]
    }
}

/// When the last of some independent units is going to be done, if each of those
/// still to do goes where it would be done first. Returns nothing if nobody is
/// working.
pub fn end_of_units(places: &[Place], to_do: usize) -> Option<Instant> {
    let now = Instant::now();
    let free_at = |place: &Place| (place.since + place.time).max(now);
    // For each place, when it is free again, and how long a unit takes there.
    let mut places: Vec<_> = places.iter().map(|place| (free_at(place), place.time)).collect();

    // Only the last units are dealt one by one. The others keep all places busy.
    let to_deal = to_do.min(UNITS_TO_DEAL);
    let units_a_second: f64 = places.iter().map(|(_, time)| 1.0 / time.as_secs_f64()).sum();
    let seconds_for_the_others = (to_do - to_deal) as f64 / units_a_second;
    for _ in 0..to_deal {
        let (free, time) = places.iter_mut().min_by_key(|(free, time)| *free + *time)?;
        *free += *time;
    }
    let last = places.into_iter().map(|(free, _)| free).max()?;
    Some(last + Duration::try_from_secs_f64(seconds_for_the_others).ok()?)
}

#[cfg(test)]
mod tests {
    use tokio::time::advance;

    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    /// In minutes from now.
    fn minutes_until(time: Instant) -> f64 {
        time.saturating_duration_since(Instant::now()).as_secs_f64() / 60.0
    }

    /// Places that have just started a unit, if it takes this many minutes there.
    fn places(times: &[u32]) -> Vec<Place> {
        let place = |minutes: &u32| Place { since: Instant::now(), time: MINUTE * *minutes };
        times.iter().map(place).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn the_next_rounds_take_as_long_as_those_before() {
        let mut rounds = Rounds::since(Instant::now());
        advance(MINUTE * 2).await;
        assert_eq!(minutes_until(rounds.one_is_over(10)), 20.0);
        // Its machine went away, and someone else had to do it again.
        advance(MINUTE * 9).await;
        assert_eq!(minutes_until(rounds.one_is_over(9)), 18.0);
        advance(MINUTE * 2).await;
        assert_eq!(minutes_until(rounds.one_is_over(8)), 16.0);
        assert_eq!(minutes_until(rounds.one_is_over(0)), 0.0);
    }

    /// As when a machine has done them without us.
    #[tokio::test(start_paused = true)]
    async fn rounds_that_we_have_not_seen_count_for_as_long_as_they_took() {
        let mut rounds = Rounds::since(Instant::now());
        advance(MINUTE * 500).await;
        assert_eq!(minutes_until(rounds.add([MINUTE * 2, MINUTE * 3, MINUTE * 2], 10)), 20.0);
        advance(MINUTE * 2).await;
        assert_eq!(minutes_until(rounds.one_is_over(9)), 18.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_faster_machine_that_arrives_soon_counts() {
        let mut rounds = Rounds::since(Instant::now());
        for _ in 0..20 {
            advance(MINUTE * 10).await;
            rounds.one_is_over(0);
        }
        for expected in [100.0, 10.0] {
            advance(MINUTE).await;
            assert_eq!(minutes_until(rounds.one_is_over(10)), expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn units_go_where_they_are_done_first() {
        let until =
            |times: &[u32], to_do| minutes_until(end_of_units(&places(times), to_do).unwrap());
        assert_eq!(until(&[10], 0), 10.0);
        assert_eq!(until(&[10], 2), 30.0);
        // One of them has to wait for a place, and takes as long as the others.
        assert_eq!(until(&[10, 10, 10], 1), 20.0);
        assert_eq!(until(&[10, 10, 10], 3), 20.0);
        // The slow machine gets none of these, because the fast one is quicker alone.
        assert_eq!(until(&[1, 60], 5), 60.0);
        assert_eq!(until(&[1, 4], 5), 6.0);
        assert!(end_of_units(&[], 5).is_none(), "nobody is working");
    }

    #[tokio::test(start_paused = true)]
    async fn units_that_are_almost_done_do_not_count_in_full() {
        let places = places(&[10, 10]);
        advance(MINUTE * 7).await;
        assert_eq!(minutes_until(end_of_units(&places, 1).unwrap()), 13.0);
        // It should be over by now, so it may end at any moment.
        advance(MINUTE * 30).await;
        assert_eq!(minutes_until(end_of_units(&places, 0).unwrap()), 0.0);
        assert_eq!(minutes_until(end_of_units(&places, 1).unwrap()), 10.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_job_with_very_many_units_takes_no_time_to_think_about() {
        let end = end_of_units(&places(&[1, 1, 2]), 100_000).unwrap();
        // Five units every two minutes, and three are already running.
        let expected = 100_000.0 / 2.5;
        assert!((minutes_until(end) - expected).abs() < 5.0, "{}", minutes_until(end));
    }
}
