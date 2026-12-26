//! For the tests that measure time.
//!
//! A virtual computer, like those of GitHub, can stop for more than a second
//! while others use the real one. What a test measures meanwhile says nothing
//! about Mulo.

use std::panic;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// A computer that is only busy does not stop for as long as this.
const PAUSE: Duration = Duration::from_millis(200);
const MOST_ATTEMPTS: u32 = 10;

/// Runs a test, and runs it again if the computer had stopped when it failed.
/// If it had not, the test is right to fail.
pub async fn on_a_steady_computer<Test>(test: impl Fn() -> Test)
where
    Test: Future<Output = ()> + Send + 'static,
{
    for attempt in 1.. {
        let (end, has_ended) = mpsc::channel();
        let watch = thread::spawn(move || longest_pause(&has_ended));
        let result = tokio::spawn(test()).await;
        drop(end);
        let pause = watch.join().unwrap();
        let Err(failure) = result else { return };
        if pause < PAUSE || attempt == MOST_ATTEMPTS {
            panic::resume_unwind(failure.into_panic());
        }
        eprintln!("the computer had stopped for {pause:?}, so the test starts again");
    }
}

/// For how long the computer stopped at most, before the test ended.
fn longest_pause(has_ended: &Receiver<()>) -> Duration {
    let mut longest = Duration::ZERO;
    loop {
        // Whatever goes beyond this short time is a pause.
        let start = Instant::now();
        let news = has_ended.recv_timeout(Duration::from_millis(10));
        longest = longest.max(start.elapsed());
        if news == Err(RecvTimeoutError::Disconnected) {
            return longest;
        }
    }
}
