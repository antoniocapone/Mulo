//! How fast files travel between this node and another one.
//!
//! Nobody tests the line on purpose, because that would only keep it busy. What
//! we know comes from the files of the jobs, while they travel.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use tokio::time::Instant;

use crate::quantity::Size;

/// How often the speed is measured again while files travel. In a shorter time
/// it would jump up and down.
const PERIOD: Duration = Duration::from_secs(3);
/// So many bytes seem to leave at once, because they only fill the buffers along
/// the way. They say nothing about those that follow.
const FIRST_BYTES: u64 = 2 << 20;
/// What travels after the last period counts only if it is at least this much.
const ENOUGH_BYTES: u64 = 2 << 20;

/// The files that travel between this node and another one.
#[derive(Default)]
pub struct Traffic {
    pub sending: Meter,
    pub receiving: Meter,
}

/// Measures the files that travel in one direction.
#[derive(Default)]
pub struct Meter(Mutex<Measure>);

#[derive(Default)]
struct Measure {
    /// How many transfers are under way.
    transfers: u32,
    /// How many bytes they still have to carry.
    left: u64,
    /// How many of the first bytes have not travelled yet.
    first_bytes: u64,
    /// When this period began, if something is travelling, and how many bytes
    /// have travelled since.
    beginning: Option<Instant>,
    bytes: u64,
    /// The speed in the period before, in bytes per second.
    speed: Option<f64>,
}

/// Some files that are travelling together. Dropping this says that they no
/// longer are.
pub struct Transfer<'a> {
    meter: &'a Meter,
    left: u64,
}

impl Meter {
    /// To be called when files of this total size are about to travel.
    pub fn start(&self, size: u64) -> Transfer<'_> {
        let mut measure = self.lock();
        if measure.transfers == 0 {
            measure.first_bytes = FIRST_BYTES;
            measure.begin_period();
        }
        measure.transfers += 1;
        measure.left += size;
        Transfer { meter: self, left: size }
    }

    /// How fast files are travelling, such as `11 MB/s`, or did the last time
    /// that there were enough to tell.
    pub fn speed(&self) -> Option<String> {
        let mut measure = self.lock();
        // If the line has stalled, nobody else notices that time goes by.
        measure.end_period_if_over();
        measure.speed.map(|speed| format!("{}/s", Size(speed as u64).in_words()))
    }

    /// How it is going, such as `330 MB left, at 11 MB/s`, as long as something
    /// is travelling.
    pub fn progress(&self) -> Option<String> {
        let speed = self.speed().map(|speed| format!(", at {speed}")).unwrap_or_default();
        let measure = self.lock();
        let left = Size(measure.left).in_words();
        (measure.transfers > 0).then(|| format!("{left} left{speed}"))
    }

    fn lock(&self) -> MutexGuard<'_, Measure> {
        self.0.lock().unwrap()
    }
}

impl Transfer<'_> {
    /// To be called whenever some bytes have travelled.
    pub fn count(&mut self, bytes: usize) {
        let bytes = self.left.min(bytes as u64);
        self.left -= bytes;
        let mut measure = self.meter.lock();
        measure.left -= bytes;
        measure.bytes += bytes;
        if measure.first_bytes > 0 {
            measure.first_bytes = measure.first_bytes.saturating_sub(bytes);
            if measure.first_bytes == 0 {
                // The buffers are full, so now it counts.
                measure.begin_period();
            }
        }
        measure.end_period_if_over();
    }
}

impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        let mut measure = self.meter.lock();
        measure.left -= self.left;
        measure.transfers -= 1;
        if measure.transfers == 0 {
            if measure.first_bytes == 0 && measure.bytes >= ENOUGH_BYTES {
                measure.end_period();
            }
            measure.beginning = None;
        }
    }
}

impl Measure {
    fn begin_period(&mut self) {
        self.beginning = Some(Instant::now());
        self.bytes = 0;
    }

    fn end_period_if_over(&mut self) {
        if self.beginning.is_some_and(|beginning| beginning.elapsed() >= PERIOD) {
            self.end_period();
        }
    }

    fn end_period(&mut self) {
        let Some(beginning) = self.beginning else { return };
        self.speed = Some(self.bytes as f64 / beginning.elapsed().as_secs_f64());
        self.begin_period();
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::sleep;

    use super::*;

    const MEGABYTE: usize = 1 << 20;

    /// Lets files travel at this speed, in megabytes per second.
    async fn travel(transfer: &mut Transfer<'_>, speed: usize, seconds: u64) {
        for _ in 0..10 * seconds {
            sleep(Duration::from_millis(100)).await;
            transfer.count(speed * MEGABYTE / 10);
        }
    }

    fn megabytes(count: u64) -> u64 {
        count << 20
    }

    #[tokio::test(start_paused = true)]
    async fn the_speed_is_that_of_the_last_seconds() {
        let meter = Meter::default();
        let mut transfer = meter.start(megabytes(1000));
        travel(&mut transfer, 10, 20).await;
        travel(&mut transfer, 30, 10).await;
        assert_eq!(meter.progress().unwrap(), "500 MB left, at 30 MB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_that_stalls_is_seen_to_be_slow() {
        let meter = Meter::default();
        let mut transfer = meter.start(megabytes(1000));
        travel(&mut transfer, 10, 20).await;
        // Whoever looks at the page asks every second.
        for _ in 0..7 {
            sleep(Duration::from_secs(1)).await;
            meter.speed();
        }
        assert_eq!(meter.progress().unwrap(), "800 MB left, at 0 B/s");
        travel(&mut transfer, 10, 10).await;
        assert_eq!(meter.progress().unwrap(), "700 MB left, at 10 MB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn the_bytes_that_only_fill_the_buffers_do_not_count() {
        let meter = Meter::default();
        let mut transfer = meter.start(megabytes(11));
        (0..100).for_each(|_| transfer.count(MEGABYTE / 100));
        travel(&mut transfer, 1, 5).await;
        assert_eq!(meter.progress().unwrap(), "5 MB left, at 1 MB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_few_bytes_say_nothing_about_the_line() {
        let meter = Meter::default();
        let mut transfer = meter.start(megabytes(3));
        travel(&mut transfer, 10, 1).await;
        drop(transfer);
        assert_eq!(meter.speed(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn transfers_that_share_the_line_are_measured_together() {
        let meter = Meter::default();
        let mut one = meter.start(megabytes(100));
        let mut other = meter.start(megabytes(200));
        tokio::join!(travel(&mut one, 10, 5), travel(&mut other, 20, 5));
        assert_eq!(meter.progress().unwrap(), "150 MB left, at 30 MB/s");
        // The other side is gone, so the rest of these files will not travel.
        drop(other);
        assert_eq!(meter.progress().unwrap(), "50 MB left, at 30 MB/s");
        drop(one);
        assert_eq!(meter.progress(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn small_files_do_not_disturb_the_measure_of_large_ones() {
        let meter = Meter::default();
        let mut transfer = meter.start(megabytes(100));
        for _ in 0..10 {
            travel(&mut transfer, 5, 1).await;
            meter.start(1000).count(1000);
        }
        assert_eq!(meter.progress().unwrap(), "50 MB left, at 5 MB/s");
    }

    #[tokio::test(start_paused = true)]
    async fn the_last_speed_is_remembered() {
        let meter = Meter::default();
        assert_eq!(meter.speed(), None);
        let mut transfer = meter.start(megabytes(20));
        travel(&mut transfer, 10, 2).await;
        drop(transfer);
        assert_eq!((meter.speed().unwrap().as_str(), meter.progress()), ("10 MB/s", None));
        sleep(Duration::from_secs(3600)).await;
        assert_eq!(meter.speed().unwrap(), "10 MB/s");
    }
}
