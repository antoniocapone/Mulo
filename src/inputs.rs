//! Lets a job take its inputs from the results of another.
//!
//! With `weights = "train.toml/best"`, a job gets what the last attempt at
//! `train.toml` leaves in the folder `best` of its results. As long as that attempt
//! is under way, the job waits. So our owner can send a whole series of jobs in the
//! evening, and find them done in the morning.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

use crate::job::Manifest;
use crate::jobs::{self, Job};
use crate::node::Node;
use crate::progress::End;

/// What a job takes from others.
pub struct Sources {
    /// Its manifest, where every input has become a place on the disk.
    pub manifest: Manifest,
    /// The jobs that have to be done before it can start.
    pub waits_for: BTreeSet<u32>,
    /// Where the inputs come from, in words.
    pub news: Vec<String>,
}

/// Finds the jobs in this list that make the inputs of a manifest. If the manifest
/// is that of a job of its own, `us` is its number: it never waits for itself.
pub fn find(jobs: &[Arc<Job>], mut manifest: Manifest, us: Option<u32>) -> Result<Sources> {
    let (mut waits_for, mut news) = (BTreeSet::new(), Vec::new());
    for (name, input) in &mut manifest.inputs {
        let Some((source, wanted)) = split(input) else {
            check_that_it_is_ready(name, input, jobs)?;
            continue;
        };
        let is_attempt = |job: &&Arc<Job>| Some(job.number) != us && is_same(&job.path, &source);
        let last = jobs.iter().rfind(is_attempt);
        let (maker, results) = match last {
            Some(job) => (describe(job), job.results.clone()),
            None => (source.display().to_string(), results_on_the_disk(&source, name)?),
        };
        *input = results.join(wanted);
        if let Some(job) = last.filter(|job| !job.has_ended()) {
            waits_for.insert(job.number);
        } else {
            ensure!(
                input.exists(),
                "in/{name} is missing: there is no {} among the results of {maker}",
                input.display()
            );
        }
        news.push(format!("in/{name} comes from {maker}: {}", input.display()));
    }
    Ok(Sources { manifest, waits_for, news })
}

/// Splits `/a/train.toml/best` into the manifest and what is wanted of its results.
/// Returns nothing if it is a common path.
fn split(input: &Path) -> Option<(PathBuf, PathBuf)> {
    let (start, wanted) = input.to_str()?.rsplit_once(".toml/")?;
    let manifest = PathBuf::from(format!("{start}.toml"));
    // Someone may have called a folder like this.
    (!manifest.is_dir()).then(|| (manifest, wanted.into()))
}

/// A common path means what is there now. Whoever names something that a job is still
/// making should know that there is a way to wait for it.
fn check_that_it_is_ready(name: &str, input: &Path, jobs: &[Arc<Job>]) -> Result<()> {
    let is_making_it = |job: &&Arc<Job>| !job.has_ended() && input.starts_with(&job.results);
    if !input.exists()
        && let Some(job) = jobs.iter().find(is_making_it)
        && let Ok(wanted) = input.strip_prefix(&job.results)
    {
        bail!(
            "in/{name} is not there yet: job {} is still making it. To wait for it, write \"{}\" in \
             the manifest",
            job.number,
            job.path.join(wanted).display()
        );
    }
    Ok(())
}

/// Whether two paths lead to the same file. One may be `/a/../b`, and the other `/b`.
fn is_same(one: &Path, other: &Path) -> bool {
    let whole = |path: &Path| fs::canonicalize(path).ok();
    one == other || whole(one).is_some_and(|one| whole(other) == Some(one))
}

/// As in "job 3, which has failed".
fn describe(job: &Job) -> String {
    if job.is_cleaned() {
        return format!("job {}, which were deleted to free space", job.number);
    }
    let end = match job.progress.report().end {
        Some(End::Failed(_)) => ", which has failed",
        Some(End::Cancelled) => ", which was cancelled",
        _ => "",
    };
    format!("job {}{end}", job.number)
}

/// The node only remembers its last jobs, but the results of older ones may still be
/// there.
fn results_on_the_disk(source: &Path, input: &str) -> Result<PathBuf> {
    let why = || format!("in/{input} comes from another job");
    let name = Manifest::read(source).with_context(why)?.job.name;
    jobs::last_results(source, &name).with_context(|| {
        format!(
            "in/{input} comes from {0}, which has left no results yet: send it first, with \
             \"mulo submit {0}\"",
            source.display()
        )
    })
}

/// Returns once the jobs that make the inputs of this one are done. Fails if one of
/// them ends in another way.
pub async fn wait_for_others(node: &Node, job: &Job) -> Result<()> {
    for number in &job.waits_for {
        let other = node.jobs.find(*number)?;
        if !other.has_ended() {
            job.progress.tell(format!("waiting for job {number}, {}", other.manifest.job.name));
            job.progress.show_waiting_for(Some(format!("job {number}")));
        }
        let end = other.progress.wait_for_the_end().await;
        if end == End::Interrupted {
            // The node is closing, so this job is about to be interrupted too.
            std::future::pending::<()>().await;
        }
        job.progress.show_waiting_for(None);
        if end != End::Done {
            // What another machine may have made of them is of no use either.
            node.jobs.keepers.dismiss(job.number)?;
            bail!("it needs the results of {}", describe(&other));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_a_manifest_is_a_part_of_its_results() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("folder.toml")).unwrap();
        let parts = |text: &str| {
            let (manifest, wanted) = split(&folder.path().join(text))?;
            let manifest = manifest.strip_prefix(folder.path()).unwrap().to_str().unwrap();
            Some(format!("{manifest} and then {}", wanted.display()))
        };
        for (input, expected) in [
            ("train.toml/best", "train.toml and then best"),
            ("../unet/draw.toml/unit-0/test", "../unet/draw.toml and then unit-0/test"),
            ("folder.toml/train.toml/best", "folder.toml/train.toml and then best"),
            // All that is there.
            ("sweep.toml/", "sweep.toml and then "),
        ] {
            assert_eq!(parts(input).as_deref(), Some(expected));
        }
        for common in ["data", "results/unet-train/best", "train.toml", "folder.toml/pictures"] {
            assert_eq!(parts(common), None, "{common}");
        }
    }
}
