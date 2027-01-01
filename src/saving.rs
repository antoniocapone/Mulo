//! Saves the results of a job where its owner wants them, and tells the diary.
//!
//! The order matters, because the node may stop at any moment. The diary says
//! that something is done only once it is on the disk. So at worst something is
//! done twice, but nothing is ever missing.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};

use crate::audit::Opinion;
use crate::best::BestRound;
use crate::diary::{Diary, DoneUnit};
use crate::job::UnitFile;
use crate::jobs::Job;
use crate::net::NodeId;
use crate::store::{Reservation, Store};
use crate::units::Division;

/// The folder with the state that the last round has left.
pub const LAST: &str = "state";
/// The folder with the state of the best round, if the job looks for it.
pub const BEST: &str = "best";

/// The folder of one job. Nobody else uses it, so nothing is ever overwritten.
pub struct ResultsFolder {
    path: PathBuf,
    store: Arc<Store>,
    diary: Arc<Diary>,
    /// The number of the job in the diary.
    job: u32,
    /// The result that holds the state, if this job has rounds.
    state: Option<String>,
    /// The best state, once we have saved it or looked for it.
    best: Mutex<Option<(UnitFile, Reservation)>>,
}

/// Creates the folder of a new job. Returns false if it is already there.
pub fn create_folder(path: &Path) -> Result<bool> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create the folder {}", parent.display()))?;
    }
    match fs::create_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("cannot create the folder {}", path.display()))
        }
    }
}

/// A job that saved nothing leaves no folder behind, which would only be in the
/// way the next time.
pub fn delete_folder_if_empty(path: &Path) {
    // This fails if there is anything inside.
    let _ = fs::remove_dir(path);
}

impl ResultsFolder {
    /// Opens the folder of a job, or creates it again if it is gone.
    pub fn open(job: &Job, store: Arc<Store>, diary: Arc<Diary>) -> Result<ResultsFolder> {
        let path = job.results.clone();
        fs::create_dir_all(&path)
            .with_context(|| format!("cannot create the folder {}", path.display()))?;
        let state = job.manifest.state().map(str::to_owned);
        Ok(ResultsFolder { path, store, diary, job: job.number, state, best: Mutex::default() })
    }

    /// How many rounds are over.
    pub fn rounds_done(&self) -> Result<u32> {
        Ok(self.diary.units_done(self.job)?.len() as u32)
    }

    /// Who did the units that are done, if they do not depend on each other. If
    /// the owner has deleted the results of some, those have to be done again.
    pub fn units_done(&self) -> Result<BTreeMap<u32, NodeId>> {
        let mut done_by = self.diary.units_done(self.job)?.pop().unwrap_or_default();
        done_by.retain(|unit, _| self.folder_of(0, *unit).exists());
        Ok(done_by)
    }

    /// Takes note of how the data are divided. Fails if units that are done got
    /// other parts of them: some items would never be used, and some twice.
    pub fn check_division(&self, division: &Division) -> Result<()> {
        let (before, now) = (self.diary.division_of(self.job)?, division.fingerprint()?);
        ensure!(
            before == now || self.units_done()?.is_empty(),
            "the data are no longer divided as before, so what is done would be of no use: submit \
             it as a new job"
        );
        self.diary.remember_division(self.job, now)
    }

    /// Saves what a unit gave back, in place of what an interrupted attempt may
    /// have left. The state is left out, because it only matters once it is
    /// averaged with the others.
    pub fn save(&self, round: u32, unit: u32, opinion: &Opinion) -> Result<()> {
        self.discard(round, unit)?;
        let folder = self.folder_of(round, unit);
        for file in &opinion.delivery.results {
            if Some(&file.path) != self.state.as_ref() {
                self.store.copy_out(file, &folder.join(file.safe_path()?))?;
            }
        }
        if self.state.is_none() {
            self.diary.unit_is_done(self.job, unit, opinion.worker, opinion.delivery.work)?;
        }
        Ok(())
    }

    /// Deletes what a unit gave back, because it turned out to be wrong.
    pub fn discard(&self, round: u32, unit: u32) -> Result<()> {
        if self.state.is_none() {
            self.diary.unit_is_not_done(self.job, unit)?;
        }
        delete_folder(&self.folder_of(round, unit))
    }

    /// Deletes what an interrupted round may have left. When it starts again, it
    /// may have fewer units than before.
    pub fn discard_round(&self, round: u32) -> Result<()> {
        delete_folder(&folder_of_round(&self.path, round))
    }

    /// Saves the state at the end of a round, in place of the previous one. The
    /// job will never do this round again.
    pub fn save_round(&self, round: u32, opinions: &[Opinion], state: &UnitFile) -> Result<()> {
        self.store.copy_out(state, &self.place_of_state(LAST, state)?)?;
        let units = opinions.iter().map(|opinion| (opinion.worker, opinion.delivery.work));
        self.diary.round_is_over(self.job, round, &units.collect::<Vec<_>>(), state)
    }

    /// The same for some rounds that a single machine has done, one after the other. If the
    /// best is among them, this is the place for its state too.
    pub fn save_rounds(
        &self,
        rounds: &[(u32, Opinion)],
        state: &UnitFile,
        best: Option<(&BestRound, &UnitFile)>,
    ) -> Result<()> {
        if let Some((_, state)) = best {
            self.copy_best(state)?;
        }
        self.store.copy_out(state, &self.place_of_state(LAST, state)?)?;
        let units = rounds.iter().map(|(round, opinion)| {
            let (worker, work) = (opinion.worker, opinion.delivery.work);
            DoneUnit { round: *round, unit: 0, worker, work }
        });
        let best = best.map(|(best, _)| best);
        self.diary.rounds_are_over(self.job, &units.collect::<Vec<_>>(), state, best)
    }

    /// The state at the end of the last round, protected in the store. If the
    /// store has lost it, there still is a copy here.
    pub fn last_state(&self) -> Result<Option<(UnitFile, Reservation)>> {
        let Some(state) = self.diary.state_of(self.job)? else { return Ok(None) };
        let kept = self.store.reserve(slice::from_ref(&state))?;
        if !self.store.has(&state) {
            let copy = self.place_of_state(LAST, &state)?;
            let is_right = self.store.add_file(&copy).is_ok_and(|(hash, _)| hash == state.hash);
            ensure!(
                is_right,
                "{} is missing or has changed, and without it the job cannot go on: submit it \
                 again, to start from the beginning",
                copy.display()
            );
        }
        Ok(Some((state, kept)))
    }

    /// Saves the state of the best round so far, in place of the previous one.
    pub fn save_best(&self, best: &BestRound, state: &UnitFile) -> Result<()> {
        self.copy_best(state)?;
        self.diary.remember_best(self.job, best)
    }

    fn copy_best(&self, state: &UnitFile) -> Result<()> {
        *self.best.lock().unwrap() = None;
        self.store.copy_out(state, &self.place_of_state(BEST, state)?)
    }

    /// The best state so far, protected in the store for whoever goes on without us. It is
    /// there as long as this folder is open.
    pub fn best_state(&self) -> Result<Option<UnitFile>> {
        let Some(name) = &self.state else { return Ok(None) };
        let mut best = self.best.lock().unwrap();
        if best.is_none() {
            let place = self.path.join(BEST).join(name);
            if !place.exists() {
                return Ok(None);
            }
            let (hash, size) = self.store.add_file(&place)?;
            let state = UnitFile { path: name.clone(), hash, size };
            let kept = self.store.reserve(slice::from_ref(&state))?;
            *best = Some((state, kept));
        }
        Ok(best.as_ref().map(|(state, _)| state.clone()))
    }

    /// Whether there still is a best state. Any other state of the same job has
    /// the same name.
    pub fn has_best(&self, any_state: &UnitFile) -> bool {
        self.place_of_state(BEST, any_state).is_ok_and(|place| place.exists())
    }

    fn folder_of(&self, round: u32, unit: u32) -> PathBuf {
        folder_of(&self.path, self.state.is_some().then_some(round), unit)
    }

    fn place_of_state(&self, folder: &str, state: &UnitFile) -> Result<PathBuf> {
        Ok(self.path.join(folder).join(state.safe_path()?))
    }
}

/// Where the results of a unit are, inside the folder of its job. Independent
/// units have no round.
pub fn folder_of(results: &Path, round: Option<u32>, unit: u32) -> PathBuf {
    let folder = round.map_or_else(|| results.to_owned(), |round| folder_of_round(results, round));
    folder.join(folder_of_unit(unit))
}

/// What the folder with the results of a unit is called.
pub fn folder_of_unit(unit: u32) -> String {
    format!("unit-{unit}")
}

pub fn folder_of_round(results: &Path, round: u32) -> PathBuf {
    results.join(format!("round-{round}"))
}

/// Deletes a folder and all that is inside, if it exists.
pub fn delete_folder(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result.with_context(|| format!("cannot delete {}", folder.display())),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::best::tests::goal;
    use crate::job::Manifest;
    use crate::jobs::Options;
    use crate::jobs::tests::{INDEPENDENT, TRAINING, manifest};
    use crate::quantity::Size;
    use crate::requester::Delivery;
    use crate::round::tests::someone;

    const STATE: &str = "state.safetensors";

    /// A job that was just sent, and what one of its units gave back.
    struct Setting {
        _folder: tempfile::TempDir,
        results: ResultsFolder,
        opinion: Opinion,
    }

    fn setting(manifest: Manifest) -> Setting {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1)).unwrap();
        let mut delivery = Delivery::default();
        delivery.results.extend(["scores.json", STATE].map(|name| {
            let (hash, size) = store.add(name.as_bytes()).unwrap();
            UnitFile { path: name.into(), hash, size }
        }));
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let (path, place) = (folder.path().join("job.toml"), folder.path().join("results"));
        let options = Options::default();
        let number = diary.add(&path, &manifest, &place, &BTreeSet::new(), &options).unwrap();
        let job = Job::new(number, path, manifest, place, options);
        let results = ResultsFolder::open(&job, store.into(), diary.into()).unwrap();
        let opinion = Opinion { worker: someone(1), delivery };
        Setting { _folder: folder, results, opinion }
    }

    impl Setting {
        fn has(&self, result: &str) -> bool {
            self.results.path.join(result).exists()
        }

        fn state(&self) -> &UnitFile {
            &self.opinion.delivery.results[1]
        }
    }

    #[test]
    fn independent_units_save_everything_and_rounds_leave_the_state_out() {
        let independent = setting(manifest(INDEPENDENT));
        independent.results.save(0, 1, &independent.opinion).unwrap();
        assert!(
            independent.has("unit-1/scores.json") && independent.has("unit-1/state.safetensors")
        );

        let training = setting(manifest(TRAINING));
        training.results.save(0, 1, &training.opinion).unwrap();
        assert!(training.has("round-0/unit-1/scores.json"));
        assert!(!training.has("round-0/unit-1/state.safetensors"));
    }

    #[test]
    fn what_turned_out_to_be_wrong_is_deleted_and_no_longer_done() {
        let job = setting(manifest(INDEPENDENT));
        job.results.save(0, 0, &job.opinion).unwrap();
        job.results.save(0, 1, &job.opinion).unwrap();
        job.results.discard(0, 0).unwrap();
        job.results.discard(0, 0).unwrap();
        assert!(!job.has("unit-0") && job.has("unit-1"));
        assert_eq!(job.results.units_done().unwrap(), BTreeMap::from([(1, someone(1))]));
    }

    #[test]
    fn nothing_is_left_of_an_attempt_that_was_interrupted() {
        let job = setting(manifest(TRAINING));
        for file in ["round-0/unit-1/half.json", "round-0/unit-7/scores.json"] {
            let file = job.results.path.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        job.results.save(0, 1, &job.opinion).unwrap();
        assert!(job.has("round-0/unit-1/scores.json") && !job.has("round-0/unit-1/half.json"));
        job.results.discard_round(0).unwrap();
        job.results.discard_round(0).unwrap();
        assert!(!job.has("round-0"));
    }

    #[test]
    fn a_unit_whose_results_were_deleted_is_not_done() {
        let job = setting(manifest(INDEPENDENT));
        for unit in 0..3 {
            job.results.save(0, unit, &job.opinion).unwrap();
        }
        fs::remove_dir_all(job.results.path.join("unit-1")).unwrap();
        let done: Vec<u32> = job.results.units_done().unwrap().into_keys().collect();
        assert_eq!(done, [0, 2]);
    }

    #[test]
    fn a_state_that_the_store_has_lost_comes_back_from_the_results() {
        let job = setting(manifest(TRAINING));
        assert!(job.results.last_state().unwrap().is_none());
        let state = job.state();
        job.results.save_round(0, slice::from_ref(&job.opinion), state).unwrap();
        assert_eq!(job.results.rounds_done().unwrap(), 1);

        let lose = || fs::remove_file(job.results.store.path(state.hash)).unwrap();
        lose();
        let (found, _kept) = job.results.last_state().unwrap().unwrap();
        assert!(found == *state && job.results.store.has(state));

        lose();
        fs::write(job.results.path.join("state").join(STATE), "of something else").unwrap();
        let error = job.results.last_state().err().unwrap().to_string();
        assert!(error.contains("is missing or has changed"), "{error}");
    }

    #[test]
    fn the_best_state_stays_when_later_rounds_replace_the_last_one() {
        let job = setting(manifest(TRAINING));
        let content = |folder: &str| fs::read(job.results.path.join(folder).join(STATE)).unwrap();
        let state = |content: &str| {
            let (hash, size) = job.results.store.add(content.as_bytes()).unwrap();
            UnitFile { path: STATE.into(), hash, size }
        };
        let best = |round, value| BestRound { round, goal: goal("lowest loss"), value };
        let (first, second, third) = (state("first"), state("second"), state("third"));
        let opinions = slice::from_ref(&job.opinion);
        assert!(!job.results.has_best(&first));

        job.results.save_round(0, opinions, &first).unwrap();
        job.results.save_best(&best(0, 0.2), &first).unwrap();
        job.results.save_round(1, opinions, &second).unwrap();
        assert_eq!((content("state"), content("best")), (b"second".into(), b"first".into()));

        job.results.save_round(2, opinions, &third).unwrap();
        job.results.save_best(&best(2, 0.1), &third).unwrap();
        assert_eq!((content("state"), content("best")), (b"third".into(), b"third".into()));
        assert!(job.results.has_best(&first));
    }

    #[test]
    fn two_jobs_never_share_a_folder_and_an_empty_one_is_not_left_behind() {
        let folder = tempfile::tempdir().unwrap();
        let place = folder.path().join("a/b");
        assert!(create_folder(&place).unwrap());
        assert!(!create_folder(&place).unwrap());
        delete_folder_if_empty(&place);
        assert!(create_folder(&place).unwrap());
        fs::write(place.join("scores.json"), "").unwrap();
        delete_folder_if_empty(&place);
        assert!(place.join("scores.json").exists());
    }
}
