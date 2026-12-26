//! Tells our owner how a job ended, when they may no longer be looking.
//!
//! A job can take hours, and a mistake can stop it after a minute. Without this,
//! its owner would have to come back again and again to find out.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::desktop;
use crate::jobs::Job;
use crate::progress::End;

/// Whoever waits for longer than this starts doing something else.
const TIME_TO_LOOK_AWAY: Duration = Duration::from_secs(10);

/// Shows a notification for each job that ends, if it is news to our owner.
pub async fn show(mut ended: Receiver<Arc<Job>>) -> Result<()> {
    loop {
        match ended.recv().await {
            Ok(job) => {
                if let Some((title, text)) = news_about(&job) {
                    desktop::notify(&title, &text).await;
                }
            }
            // So many have ended at once that the first are already forgotten.
            Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return Ok(()),
        }
    }
}

/// A title and a text, unless our owner knows already how the job ended.
fn news_about(job: &Job) -> Option<(String, String)> {
    if job.sent_at.is_some_and(|time| time.elapsed() < TIME_TO_LOOK_AWAY) {
        return None;
    }
    let (number, name) = (job.number, &job.manifest.job.name);
    match job.progress.report().end {
        Some(End::Done) => Some((
            format!("Job {number}, {name}, is done"),
            format!("The results are in {}", job.results.display()),
        )),
        // Not the reason, because it may contain words of another machine.
        Some(End::Failed(_)) => Some((
            format!("Job {number}, {name}, has failed"),
            "To see why, open Mulo or run \"mulo jobs\"".into(),
        )),
        // Our owner did this, or the job goes on when the node starts again.
        Some(End::Cancelled | End::Interrupted) | None => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use tokio::time::{Instant, advance};

    use super::*;
    use crate::jobs::tests::{TRAINING, manifest};

    /// A job that ended in this way.
    fn job_with(end: End) -> Job {
        let job = manifest(TRAINING);
        let job = Job::new(3, "/job.toml".into(), job, "/results/job".into(), BTreeSet::new());
        job.progress.end(end);
        job
    }

    fn no_luck() -> End {
        End::Failed("<b>no luck</b>".into())
    }

    #[tokio::test(start_paused = true)]
    async fn an_owner_who_may_not_be_looking_hears_how_a_job_ended() {
        for (end, title, text) in [
            (End::Done, "Job 3, job, is done", "The results are in /results/job"),
            (no_luck(), "Job 3, job, has failed", "To see why, open Mulo or run \"mulo jobs\""),
        ] {
            let mut job = job_with(end);
            job.sent_at = Some(Instant::now());
            assert_eq!(news_about(&job), None, "whoever has just sent it is still looking");
            advance(TIME_TO_LOOK_AWAY).await;
            assert_eq!(news_about(&job), Some((title.into(), text.into())));
        }
    }

    #[test]
    fn nobody_is_looking_when_a_job_goes_on_after_a_restart() {
        assert!(news_about(&job_with(End::Done)).is_some());
        assert!(news_about(&job_with(no_luck())).is_some());
    }

    #[test]
    fn what_our_owner_did_is_no_news_to_them() {
        assert_eq!(news_about(&job_with(End::Cancelled)), None);
        assert_eq!(news_about(&job_with(End::Interrupted)), None);
    }
}
