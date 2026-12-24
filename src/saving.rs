//! Saves the results of a job where its owner wants them.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::job::{UnitFile, Work, WorkUnit};
use crate::requester::Delivery;
use crate::store::Store;

/// The folder of one job. Nobody else uses it, so nothing is ever overwritten.
pub struct ResultsFolder {
    path: PathBuf,
    store: Arc<Store>,
    /// The result that holds the state, if this job has one.
    state: Option<String>,
}

impl ResultsFolder {
    /// Creates the folder. It must not be there yet.
    pub fn create(path: &Path, work: &Work, store: Arc<Store>) -> Result<ResultsFolder> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create the folder {}", parent.display()))?;
        }
        match fs::create_dir(path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                bail!("{} already exists: delete it, or choose another folder", path.display())
            }
            result => {
                result.with_context(|| format!("cannot create the folder {}", path.display()))?
            }
        }
        let state = match work {
            Work::Map { .. } => None,
            Work::Rounds { state, .. } => Some(state.clone()),
        };
        Ok(ResultsFolder { path: path.to_owned(), store, state })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Saves what a unit gave back. Its state is left out, because it only
    /// matters once it is averaged with the others.
    pub fn save(&self, unit: &WorkUnit, delivery: &Delivery) -> Result<()> {
        let folder = self.folder_of(unit);
        for file in &delivery.results {
            if Some(&file.path) != self.state.as_ref() {
                self.store.copy_out(file, &folder.join(file.safe_path()?))?;
            }
        }
        Ok(())
    }

    /// Deletes what a unit gave back, because it turned out to be wrong.
    pub fn discard(&self, unit: &WorkUnit) -> Result<()> {
        let folder = self.folder_of(unit);
        match fs::remove_dir_all(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result.with_context(|| format!("cannot delete {}", folder.display())),
        }
    }

    /// Saves the state at the end of a round, in place of the previous one.
    pub fn save_state(&self, average: &UnitFile, name: &str) -> Result<()> {
        self.store.copy_out(average, &self.path.join("state").join(name))
    }

    fn folder_of(&self, unit: &WorkUnit) -> PathBuf {
        let name = format!("unit-{}", unit.unit);
        match self.state {
            None => self.path.join(name),
            Some(_) => self.path.join(format!("round-{}", unit.round)).join(name),
        }
    }
}

impl Drop for ResultsFolder {
    /// A job that saved nothing leaves no folder behind, which would only be in
    /// the way the next time. This fails if there is anything inside.
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quantity::Size;
    use crate::round::tests::unit;

    /// A place for the results of a job, and what one of its units gave back.
    fn job(work: Work) -> (tempfile::TempDir, Result<ResultsFolder>, Delivery) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1)).unwrap();
        let results = ["scores.json", "state.safetensors"].map(|name| {
            let (hash, size) = store.add(name.as_bytes()).unwrap();
            UnitFile { path: name.into(), hash, size }
        });
        let mut delivery = Delivery::default();
        delivery.results.extend(results);
        let results = ResultsFolder::create(&folder.path().join("a/b"), &work, Arc::new(store));
        (folder, results, delivery)
    }

    #[test]
    fn independent_units_save_everything_and_rounds_leave_the_state_out() {
        let (folder, results, delivery) = job(Work::Map { units: 2 });
        results.unwrap().save(&unit(1), &delivery).unwrap();
        assert!(folder.path().join("a/b/unit-1/scores.json").exists());
        assert!(folder.path().join("a/b/unit-1/state.safetensors").exists());

        let state = "state.safetensors".to_owned();
        let (folder, results, delivery) = job(Work::Rounds { rounds: 2, units: 2, state });
        results.unwrap().save(&unit(1), &delivery).unwrap();
        assert!(folder.path().join("a/b/round-0/unit-1/scores.json").exists());
        assert!(!folder.path().join("a/b/round-0/unit-1/state.safetensors").exists());
    }

    #[test]
    fn what_turned_out_to_be_wrong_is_deleted() {
        let (folder, results, delivery) = job(Work::Map { units: 2 });
        let results = results.unwrap();
        results.save(&unit(0), &delivery).unwrap();
        results.save(&unit(1), &delivery).unwrap();
        results.discard(&unit(0)).unwrap();
        results.discard(&unit(0)).unwrap();
        assert!(!folder.path().join("a/b/unit-0").exists());
        assert!(folder.path().join("a/b/unit-1").exists());
    }

    #[test]
    fn two_jobs_never_share_a_folder_and_an_empty_one_is_not_left_behind() {
        let (folder, results, _) = job(Work::Map { units: 2 });
        let path = folder.path().join("a/b");
        let store = results.as_ref().unwrap().store.clone();
        let again = || ResultsFolder::create(&path, &Work::Map { units: 2 }, store.clone());
        assert!(again().err().unwrap().to_string().contains("already exists"));
        drop(results);
        assert!(again().is_ok());
    }
}
