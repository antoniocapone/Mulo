//! Deletes the results of old jobs, when our owner needs the space.
//!
//! What takes the space are the networks and the files that units have left. So these are
//! all that goes. The metrics stay, and with them the charts, and so do the log and the
//! recipe, which are next to the results: who wants the same results again can make them.
//! Whatever our owner has added to the folder stays too.
//!
//! Nothing goes that is still of use, or that our owner wants to keep. And nothing ever
//! goes by itself: our owner first sees how much space each job takes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use serde::Serialize;
use tokio::task::spawn_blocking;

use crate::job_settings;
use crate::jobs::Job;
use crate::keepers::Keepers;
use crate::metrics;
use crate::node::Node;
use crate::quantity::Size;
use crate::saving::{self, BEST, LAST};

/// A job whose results can be deleted.
#[derive(Debug, Serialize)]
pub struct Cleanable {
    pub number: u32,
    pub name: String,
    pub settings: String,
    pub note: String,
    /// How the job has ended.
    pub state: String,
    pub bytes: u64,
    /// The same, such as `1.4 GB`.
    pub size: String,
}

/// All jobs whose results can be deleted, in the order in which they were sent.
pub async fn find(node: &Node) -> Result<Vec<Cleanable>> {
    let jobs = node.jobs.list();
    let may_go = |job: &&Arc<Job>| why_they_stay(job, &jobs, &node.jobs.keepers).is_none();
    let chosen: Vec<Arc<Job>> = jobs.iter().filter(may_go).cloned().collect();
    measure(chosen).await
}

/// Measures the results of these jobs, and leaves out those that take no space. There may
/// be thousands of files to look at.
async fn measure(jobs: Vec<Arc<Job>>) -> Result<Vec<Cleanable>> {
    let all = spawn_blocking(move || {
        let all = jobs.iter().map(|job| {
            let bytes = what_goes(&job.results).iter().map(|path| size_of(path)).sum();
            Cleanable {
                number: job.number,
                name: job.manifest.job.name.clone(),
                settings: job_settings::describe(&job.manifest.settings),
                note: job.note().in_words(),
                state: job.describe(),
                bytes,
                size: Size(bytes).in_words(),
            }
        });
        all.filter(|job| job.bytes > 0).collect()
    });
    Ok(all.await?)
}

/// Deletes the results of a job. It cannot go on any more.
pub async fn clean(node: &Node, number: u32) -> Result<()> {
    // From here on nobody begins to use them.
    let job = node.jobs.give_up_results(number)?;
    let delete = move || {
        what_goes(&job.results).iter().try_for_each(|path| {
            let is_folder = fs::symlink_metadata(path).is_ok_and(|about| about.is_dir());
            if is_folder {
                return saving::delete_folder(path);
            }
            fs::remove_file(path).with_context(|| format!("cannot delete {}", path.display()))
        })
    };
    spawn_blocking(delete).await?
}

/// Why the results of a job cannot be deleted now, if there is a reason.
pub fn why_they_stay(job: &Job, jobs: &[Arc<Job>], keepers: &Keepers) -> Option<String> {
    let needs_them = |other: &&Arc<Job>| {
        let uses_them =
            || other.manifest.inputs.values().any(|from| from.starts_with(&job.results));
        !other.has_ended() && (other.waits_for.contains(&job.number) || uses_them())
    };
    let is_newer = |other: &&Arc<Job>| other.number > job.number && other.results == job.results;
    if !job.has_ended() {
        Some("it is still running".into())
    } else if job.note().is_kept {
        Some(format!("you want to keep them, until \"mulo note {} --no-keep\"", job.number))
    } else if let Some(other) = jobs.iter().find(needs_them) {
        Some(format!("job {} needs them", other.number))
    } else if let Some(other) = jobs.iter().find(is_newer) {
        Some(format!("job {} now has its own there", other.number))
    } else if keepers.of(job.number).is_some() {
        Some("another machine still has a part of them".into())
    } else {
        None
    }
}

/// The files and folders that Mulo has saved for a job, besides the metrics.
fn what_goes(results: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for (name, place) in folders_in(results) {
        if name == LAST || name == BEST {
            all.push(place);
        } else if is_numbered(&name, "unit-") {
            all.extend(files_of_unit(&place));
        } else if is_numbered(&name, "round-") {
            let units = folders_in(&place).into_iter();
            let units = units.filter(|(name, _)| is_numbered(name, "unit-"));
            all.extend(units.flat_map(|(_, unit)| files_of_unit(&unit)));
        }
    }
    all
}

/// Links do not count, because what they lead to is not in the folder.
fn folders_in(place: &Path) -> Vec<(String, PathBuf)> {
    let entries = fs::read_dir(place).into_iter().flatten().flatten();
    let folders = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    folders.map(|entry| (entry.file_name().to_string_lossy().into(), entry.path())).collect()
}

fn files_of_unit(unit: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(unit).into_iter().flatten().flatten();
    entries.filter(|entry| entry.file_name() != metrics::FILE).map(|entry| entry.path()).collect()
}

fn is_numbered(name: &str, start: &str) -> bool {
    name.strip_prefix(start).is_some_and(|number| number.parse::<u32>().is_ok())
}

fn size_of(path: &Path) -> u64 {
    let Ok(about) = fs::symlink_metadata(path) else { return 0 };
    if !about.is_dir() {
        return about.len();
    }
    let entries = fs::read_dir(path).into_iter().flatten().flatten();
    entries.map(|entry| size_of(&entry.path())).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_mulo_has_saved_goes_and_the_metrics_stay() {
        let folder = tempfile::tempdir().unwrap();
        let (results, elsewhere) = (folder.path().join("results"), folder.path().join("elsewhere"));
        let write = |place: &Path| {
            fs::create_dir_all(place.parent().unwrap()).unwrap();
            fs::write(place, "1234567890").unwrap();
        };
        let to_go = ["state/net", "best/net", "unit-1/a/b", "round-0/unit-0/picture"];
        let to_stay = [
            "my notes",
            "unit-1/metrics.json",
            "round-0/unit-0/metrics.json",
            "round-0/mine/file",
            "unit-of-mine/file",
        ];
        to_go.iter().chain(&to_stay).for_each(|name| write(&results.join(name)));
        write(&elsewhere.join("file"));
        std::os::unix::fs::symlink(&elsewhere, results.join("unit-2")).unwrap();

        let found = what_goes(&results);
        assert_eq!(found.iter().map(|path| size_of(path)).sum::<u64>(), 40);
        let goes = |name: &&str| found.iter().any(|path| results.join(name).starts_with(path));
        assert!(to_go.iter().all(&goes), "{found:?}");
        assert!(!to_stay.iter().any(&goes), "{found:?}");
        assert!(!goes(&"unit-2/file"), "{found:?}");
    }
}
