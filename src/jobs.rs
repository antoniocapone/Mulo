//! The jobs that our owner has sent.
//!
//! They belong to the node, not to whoever sent them. So they go on when a
//! terminal or a page is closed, until they end or their owner cancels them.

use std::iter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::job::{Manifest, Work};
use crate::node::Node;
use crate::progress::{End, Progress, UnitState};
use crate::quantity::count;
use crate::saving::ResultsFolder;
use crate::submit;

/// Jobs that have ended are remembered as long as there are no more than these.
const MOST_JOBS: usize = 50;

#[derive(Default)]
pub struct Jobs(Mutex<List>);

#[derive(Default)]
struct List {
    /// In the order in which they were sent.
    jobs: Vec<Arc<Job>>,
    last_number: u32,
}

pub struct Job {
    /// What its owner calls it. Names may be the same.
    pub number: u32,
    pub manifest: Manifest,
    pub results: PathBuf,
    pub progress: Progress,
    cancelled: Notify,
}

/// Where the results go, unless the owner says otherwise.
pub fn usual_results(manifest: &Path, name: &str) -> PathBuf {
    manifest.with_file_name("results").join(name)
}

/// The usual folder, with a number if there already is one with that name.
pub fn new_results(manifest: &Path, name: &str) -> PathBuf {
    let usual = usual_results(manifest, name);
    let numbered = (2..).map(|number| usual.with_file_name(format!("{name}-{number}")));
    iter::once(usual.clone()).chain(numbered).find(|folder| !folder.exists()).unwrap()
}

/// Starts the job that a manifest describes. From here on it goes on by itself.
pub fn start(node: &Arc<Node>, path: &Path, results: Option<&Path>) -> Result<Arc<Job>> {
    // The folder where the node runs means nothing to our owner.
    let are_whole = path.is_absolute() && results.is_none_or(Path::is_absolute);
    ensure!(are_whole, "write the whole path of the manifest and of the results, from /");
    let manifest = Manifest::read(path)?;
    let results = results.map_or_else(|| usual_results(path, &manifest.job.name), Path::to_owned);
    let folder = ResultsFolder::create(&results, &manifest.work, node.store.clone())?;
    let job = node.jobs.add(manifest, results);
    tokio::spawn(carry_through(node.clone(), job.clone(), folder));
    Ok(job)
}

/// Runs a job until it ends, for whatever reason.
async fn carry_through(node: Arc<Node>, job: Arc<Job>, folder: ResultsFolder) {
    let mut work = JoinSet::new();
    work.spawn(submit::run_job(node, job.manifest.clone(), folder, job.progress.clone()));
    let end = tokio::select! {
        Some(result) = work.join_next() => match result.map_err(anyhow::Error::from).flatten() {
            Ok(()) => End::Done,
            Err(error) => End::Failed(format!("{error:#}")),
        },
        () = job.cancelled.notified() => End::Cancelled,
    };
    work.shutdown().await;
    job.progress.end(end);
}

impl Jobs {
    pub fn list(&self) -> Vec<Arc<Job>> {
        self.0.lock().unwrap().jobs.clone()
    }

    pub fn find(&self, number: u32) -> Result<Arc<Job>> {
        let job = self.list().into_iter().find(|job| job.number == number);
        job.with_context(|| format!("there is no job {number}: \"mulo jobs\" lists them"))
    }

    /// Cancels all jobs, because the node is closing. Returns when nothing of
    /// them is running any more.
    pub async fn stop_everything(&self) {
        let jobs = self.list();
        jobs.iter().for_each(|job| job.cancel());
        for job in jobs {
            job.progress.wait_for_the_end().await;
        }
    }

    fn add(&self, manifest: Manifest, results: PathBuf) -> Arc<Job> {
        let mut list = self.0.lock().unwrap();
        while list.jobs.len() >= MOST_JOBS
            && let Some(oldest) = list.jobs.iter().position(|job| job.has_ended())
        {
            list.jobs.remove(oldest);
        }
        list.last_number += 1;
        let job = Arc::new(Job {
            number: list.last_number,
            manifest,
            results,
            progress: Progress::default(),
            cancelled: Notify::new(),
        });
        list.jobs.push(job.clone());
        job
    }
}

impl Job {
    /// Stops the job soon. What it has saved so far stays.
    pub fn cancel(&self) {
        self.cancelled.notify_one();
    }

    pub fn has_ended(&self) -> bool {
        self.progress.report().end.is_some()
    }

    /// How it is going, in a few words.
    pub fn describe(&self) -> String {
        let report = self.progress.report();
        let is_done = |unit: &&UnitState| matches!(unit, UnitState::DoneBy(_));
        let units_done = |round: &Vec<UnitState>| round.iter().filter(is_done).count() as u32;
        match (&report.end, &self.manifest.work) {
            (Some(End::Done), _) => "done".into(),
            (Some(End::Failed(reason)), _) => format!("failed: {reason}"),
            (Some(End::Cancelled), _) => "cancelled".into(),
            (None, Work::Map { units }) => {
                let done: u32 = report.rounds.iter().map(units_done).sum();
                format!("{done} of {} done", count(*units, "unit"))
            }
            (None, Work::Rounds { rounds: all, units, .. }) => {
                let is_over = |round: &&Vec<UnitState>| units_done(round) == *units;
                let done = report.rounds.iter().filter(is_over).count();
                format!("{done} of {} done", count(*all, "round"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOB: &str = r#"
        [job]
        name = "job"
        image = "torch"
        code = "code"
        run = ["python", "/job/train.py"]
        [work]
        kind = "rounds"
        rounds = 3
        units = 2
        state = "state.safetensors"
    "#;

    fn add_to(jobs: &Jobs) -> Arc<Job> {
        jobs.add(toml::from_str(JOB).unwrap(), PathBuf::new())
    }

    #[test]
    fn old_jobs_are_forgotten_but_never_one_that_is_still_running() {
        let jobs = Jobs::default();
        let running = add_to(&jobs);
        (0..2 * MOST_JOBS).for_each(|_| add_to(&jobs).progress.end(End::Done));
        assert_eq!(jobs.list().len(), MOST_JOBS);
        assert!(jobs.find(running.number).is_ok());
        assert!(jobs.find(running.number + 1).is_err());
        assert_eq!(add_to(&jobs).number as usize, 2 * MOST_JOBS + 2);
    }

    #[test]
    fn the_folder_proposed_for_the_results_is_always_new() {
        let folder = tempfile::tempdir().unwrap();
        let manifest = folder.path().join("job.toml");
        for expected in ["job", "job-2", "job-3"] {
            let results = new_results(&manifest, "job");
            assert_eq!(results, folder.path().join("results").join(expected));
            std::fs::create_dir_all(results).unwrap();
        }
    }

    #[test]
    fn a_round_counts_once_all_its_units_are_done() {
        let job = add_to(&Jobs::default());
        let node = crate::round::tests::someone(1);
        let (done, running) = (UnitState::DoneBy(node), UnitState::RunningOn(node));
        assert_eq!(job.describe(), "0 of 3 rounds done");
        job.progress.show_units(0, vec![done, done]);
        job.progress.show_units(1, vec![done, running]);
        assert_eq!(job.describe(), "1 of 3 rounds done");
        job.progress.end(End::Failed("no luck".into()));
        assert_eq!(job.describe(), "failed: no luck");
    }
}
