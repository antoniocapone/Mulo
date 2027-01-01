//! What a job that was left with a machine takes from another one that is there too.
//!
//! A network can only be tried once it is trained. If both jobs are left with the same
//! machine, it can do one after the other: it already has what the first one leaves.
//! `chains.rs` is how they get there, and `errands.rs` how they are done.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::job::{self, Manifest, UnitFile, is_plain_name};
use crate::saving::{self, BEST, LAST};
use crate::store::FileHash;

/// An input of a job that another job is still making.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AwaitedInput {
    /// The name of the input.
    pub input: String,
    /// What the requester calls the job that makes it.
    pub made_by: String,
    /// The place of the input among the results of that job, such as `best`.
    pub wanted: String,
}

impl AwaitedInput {
    /// Fails if it makes no sense. The requester may be anyone.
    pub fn check(&self) -> Result<()> {
        ensure!(is_plain_name(&self.input), "an input must be named with a plain word");
        Ok(())
    }

    /// Takes the input from what the other job has left. Every file gets the path that the
    /// units see, which is the same as if it came from the disk of the requester.
    pub fn find_in(&self, left: &[UnitFile]) -> Vec<UnitFile> {
        let take = |file: &UnitFile| {
            let path = format!("in/{}/{}", self.input, self.path_of(file)?);
            Some(UnitFile { path, ..file.clone() })
        };
        left.iter().filter_map(take).collect()
    }

    /// The path of a file inside the input. Missing if it is not a part of it.
    fn path_of<'a>(&self, file: &'a UnitFile) -> Option<&'a str> {
        if file.path == self.wanted {
            return file.path.rsplit('/').next();
        }
        let path = file.path.strip_prefix(&self.wanted)?.strip_prefix('/')?;
        (!path.split('/').any(job::is_left_aside)).then_some(path)
    }
}

/// Whether the machine that does all of a job has this part of its results in the end. What
/// it leaves in each round is not there any more, because the requester may have taken it.
pub fn is_there_in_the_end(wanted: &str, job: &Manifest) -> bool {
    let folder = wanted.split('/').next().unwrap_or_default();
    match job.state() {
        Some(_) => folder == LAST || folder == BEST && job.best().is_some(),
        None => (0..job.units_per_round()).any(|unit| folder == saving::folder_of_unit(unit)),
    }
}

/// The same files at the place that they have among the results of their job.
pub fn placed_in<'a>(
    folder: &'a str,
    files: impl IntoIterator<Item = &'a UnitFile>,
) -> impl Iterator<Item = UnitFile> {
    let place = move |file: &UnitFile| format!("{folder}/{}", file.path);
    files.into_iter().map(move |file| UnitFile { path: place(file), ..file.clone() })
}

/// A hash that changes if any of these files is another one. Their order does not matter.
pub fn fingerprint<'a>(files: impl IntoIterator<Item = &'a UnitFile>) -> FileHash {
    let mut lines: Vec<String> =
        files.into_iter().map(|file| format!("{} {}", file.hash, file.path)).collect();
    lines.sort();
    FileHash::of(lines.join("\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<UnitFile> {
        let file = |path: &&str| UnitFile {
            path: path.to_string(),
            hash: FileHash::of(path.as_bytes()),
            size: 1,
        };
        paths.iter().map(file).collect()
    }

    fn taken(wanted: &str, left: &[&str]) -> Vec<String> {
        let (input, made_by) = ("weights".into(), "train-1".into());
        let awaited = AwaitedInput { input, made_by, wanted: wanted.into() };
        awaited.find_in(&files(left)).into_iter().map(|file| file.path).collect()
    }

    #[test]
    fn an_input_has_the_same_paths_as_if_it_came_from_the_disk() {
        let left = ["best/net/unet.pt", "best/notes", "bestiary/cat", "state/net/unet.pt"];
        assert_eq!(taken("best", &left), ["in/weights/net/unet.pt", "in/weights/notes"]);
        assert_eq!(taken("best/net", &left), ["in/weights/unet.pt"]);
        assert_eq!(taken("best/net/unet.pt", &left), ["in/weights/unet.pt"]);
        assert!(taken("worst", &left).is_empty());
        // Nobody finds these on the disk either.
        let hidden = ["unit-0/.cache/a", "unit-0/__pycache__/b", "unit-0/c"];
        assert_eq!(taken("unit-0", &hidden), ["in/weights/c"]);
    }

    #[test]
    fn the_order_of_files_does_not_change_their_fingerprint() {
        let (some, others) = (files(&["a", "b"]), files(&["b", "a"]));
        assert_eq!(fingerprint(&some), fingerprint(&others));
        let renamed = [UnitFile { path: "c".into(), ..some[0].clone() }, some[1].clone()];
        assert_ne!(fingerprint(&some), fingerprint(&renamed));
        assert_ne!(fingerprint(&some), fingerprint(&some[..1]));
    }
}
