//! Remembers the libraries that this node has got for its jobs.
//!
//! The next job with the same list gets the same files. So it needs no
//! Internet, and a library whose version is not written in the manifest does
//! not change from one job to the next.

use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::job::{Program, UnitFile};
use crate::store::Store;

/// The oldest lists are forgotten. The files themselves are in the store.
const MOST_LISTS: usize = 20;

/// It is a small file, `libraries.json` in the node's folder.
pub(super) struct Shelf {
    path: PathBuf,
    lists: Vec<List>,
}

#[derive(Serialize, Deserialize)]
struct List {
    /// The ID of the image that they complete.
    image: String,
    /// As they are written in the manifest.
    libraries: Vec<String>,
    /// Those that the manifest wants, if any.
    #[serde(default)]
    versions: Vec<String>,
    files: Vec<UnitFile>,
}

impl Shelf {
    pub(super) fn open(path: PathBuf) -> Shelf {
        // If this cannot be read, the libraries are only got once more.
        let text = fs::read_to_string(&path).unwrap_or_default();
        Shelf { path, lists: serde_json::from_str(&text).unwrap_or_default() }
    }

    /// The files of the libraries of a job, if the store has not lost any of them.
    pub(super) fn find(&self, image: &str, job: &Program, store: &Store) -> Option<Vec<UnitFile>> {
        let list = self.lists.iter().find(|list| list.is_for(image, job))?;
        list.files.iter().all(|file| store.has(file)).then(|| list.files.clone())
    }

    pub(super) fn put(&mut self, image: &str, job: &Program, files: Vec<UnitFile>) -> Result<()> {
        self.lists.retain(|list| !list.is_for(image, job));
        if self.lists.len() == MOST_LISTS {
            self.lists.remove(0);
        }
        let (libraries, versions) = (job.libraries.clone(), job.versions.clone());
        self.lists.push(List { image: image.into(), libraries, versions, files });
        Ok(fs::write(&self.path, serde_json::to_string(&self.lists)?)?)
    }
}

impl List {
    fn is_for(&self, image: &str, job: &Program) -> bool {
        self.image == image && self.libraries == job.libraries && self.versions == job.versions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::tests::{INDEPENDENT, manifest};
    use crate::quantity::Size;

    /// What the manifest of a job says that wants these.
    fn job_with(libraries: &[&str], versions: &[&str]) -> Program {
        let owned = |list: &[&str]| list.iter().map(ToString::to_string).collect();
        let (libraries, versions) = (owned(libraries), owned(versions));
        Program { libraries, versions, ..manifest(INDEPENDENT).job }
    }

    #[test]
    fn libraries_stay_the_same_until_the_store_loses_one_of_their_files() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1)).unwrap();
        let (hash, size) = store.add(&b"code"[..]).unwrap();
        let files = vec![UnitFile { path: "libraries/python/timm.py".into(), hash, size }];
        let timm = job_with(&["timm"], &[]);

        let path = folder.path().join("libraries.json");
        Shelf::open(path.clone()).put("torch", &timm, files.clone()).unwrap();
        // The node has started again.
        let shelf = Shelf::open(path);
        assert_eq!(shelf.find("torch", &timm, &store), Some(files));
        assert_eq!(shelf.find("another image", &timm, &store), None);
        for others in [job_with(&["einops", "timm"], &[]), job_with(&["timm"], &["timm==1.0"])] {
            assert_eq!(shelf.find("torch", &others, &store), None);
        }

        fs::remove_file(store.path(hash)).unwrap();
        assert_eq!(shelf.find("torch", &timm, &store), None);
    }

    #[test]
    fn only_the_latest_lists_are_remembered_and_each_of_them_once() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1)).unwrap();
        let mut shelf = Shelf::open(folder.path().join("libraries.json"));
        let list = |number: usize| job_with(&[&format!("library-{number}")], &[]);
        for number in (0..=MOST_LISTS).chain([MOST_LISTS]) {
            shelf.put("torch", &list(number), Vec::new()).unwrap();
        }
        assert_eq!(shelf.lists.len(), MOST_LISTS);
        assert_eq!(shelf.find("torch", &list(0), &store), None);
        assert!(shelf.find("torch", &list(1), &store).is_some());
    }
}
