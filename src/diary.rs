//! Remembers the jobs of our owner, and how far each of them has got.
//!
//! A node may stop at any moment, even because the power is cut. When it starts
//! again, its jobs go on from what this diary says. It is a small SQLite
//! database, `jobs.sqlite` in the node's folder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::de::DeserializeOwned;

use crate::best::BestRound;
use crate::files;
use crate::job::{Manifest, UnitFile};
use crate::jobs::{Job, Options};
use crate::keepers::Keeper;
use crate::last_lines::LastLines;
use crate::net::NodeId;
use crate::notes::Note;
use crate::progress::{End, UnitState};

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS jobs (
        number   INTEGER PRIMARY KEY AUTOINCREMENT,
        path     TEXT NOT NULL,  -- where the manifest is
        manifest TEXT NOT NULL,  -- what it said when the job was sent, or resumed
        results  TEXT NOT NULL,  -- the folder where they go
        only_on  TEXT,           -- the only machines that may work on it, if any
        units    TEXT,           -- how many our owner wants in a round, if they have said it
        settings TEXT,           -- those that our owner has chosen for it
        waits_for TEXT,          -- the jobs whose results it needs, if any
        precedence TEXT,         -- those with a larger one come first
        divided  TEXT,           -- how its units share the data, if they do
        files    TEXT,           -- scripts and inputs, once the store has them
        libraries TEXT,          -- those that it was left with elsewhere before its time
        state    TEXT,           -- what the last round has left
        best     TEXT,           -- the best round so far, if the job looks for it
        keeper   TEXT,           -- the machine that goes on with it while we are away, if any
        resumed_at TEXT,         -- how many rounds were done when it was last resumed
        ended    TEXT,           -- how, or nothing if the job has to go on
        lines    TEXT,           -- the last that it said before it ended
        note     TEXT,           -- what our owner has written about it, if anything
        cleaned  TEXT            -- true if its results were deleted to free space
    ) STRICT;
    CREATE TABLE IF NOT EXISTS done (
        job    INTEGER NOT NULL,
        round  INTEGER NOT NULL,  -- 0 if the job has no rounds
        unit   INTEGER NOT NULL,
        worker TEXT NOT NULL,     -- who did it
        work   REAL,              -- how much work it was
        PRIMARY KEY (job, round, unit)
    ) STRICT;
";

/// Those that the first diaries did not have. They did not say how much work a unit was
/// either.
const LATER_COLUMNS: [&str; 13] = [
    "only_on",
    "units",
    "waits_for",
    "divided",
    "best",
    "lines",
    "resumed_at",
    "precedence",
    "keeper",
    "settings",
    "libraries",
    "note",
    "cleaned",
];

pub struct Diary {
    database: Mutex<Connection>,
}

/// A unit of a round, who did it, and how much work it was.
pub struct DoneUnit {
    pub round: u32,
    pub unit: u32,
    pub worker: NodeId,
    pub work: f64,
}

impl Diary {
    pub fn open(path: &Path) -> Result<Diary> {
        let database = files::open_database(path, TABLES)?;
        files::add_columns(&database, "jobs", "TEXT", &LATER_COLUMNS)?;
        files::add_columns(&database, "done", "REAL", &["work"])?;
        Ok(Diary { database: Mutex::new(database) })
    }

    /// All the jobs that it remembers, in the order in which they were sent.
    pub fn jobs(&self) -> Result<Vec<Job>> {
        let numbers: Vec<u32> = {
            let database = self.database();
            let mut query = database.prepare("SELECT number FROM jobs ORDER BY number")?;
            query.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?
        };
        numbers.into_iter().map(|number| self.job(number)).collect()
    }

    pub fn job(&self, number: u32) -> Result<Job> {
        let (path, manifest, results, ended): (String, String, String, Option<String>) =
            self.database().query_row(
                "SELECT path, manifest, results, ended FROM jobs WHERE number = ?",
                [number],
                |row| row.try_into(),
            )?;
        let manifest: Manifest = serde_json::from_str(&manifest)?;
        let only_on = self.read("SELECT only_on FROM jobs WHERE number = ?", number)?;
        let units = self.read("SELECT units FROM jobs WHERE number = ?", number)?;
        let precedence = self.read("SELECT precedence FROM jobs WHERE number = ?", number)?;
        let settings = self.read("SELECT settings FROM jobs WHERE number = ?", number)?;
        let options = Options {
            only_on: only_on.unwrap_or_default(),
            units,
            settings: settings.unwrap_or_default(),
            precedence: precedence.unwrap_or(0),
        };
        let waits_for = self.read("SELECT waits_for FROM jobs WHERE number = ?", number)?;
        let mut job = Job::new(number, path.into(), manifest, results.into(), options);
        job.waits_for = waits_for.unwrap_or_default();
        let resumed_at = self.read("SELECT resumed_at FROM jobs WHERE number = ?", number)?;
        job.resumed_at = resumed_at.unwrap_or(0);
        let note: Option<Note> = self.read("SELECT note FROM jobs WHERE number = ?", number)?;
        job.write_note(note.unwrap_or_default());
        let is_cleaned = self.read("SELECT cleaned FROM jobs WHERE number = ?", number)?;
        job.is_cleaned = is_cleaned.unwrap_or(false).into();
        for (round, done_by) in self.units_done(number)?.iter().enumerate() {
            job.progress.show_units(round as u32, states_of(done_by));
        }
        let best: Option<BestRound> =
            self.read("SELECT best FROM jobs WHERE number = ?", number)?;
        // If our owner has changed the goal, it means nothing any more.
        if let Some(best) = best.filter(|best| job.manifest.best() == Some(&best.goal)) {
            job.progress.show_best(best);
        }
        let lines: Option<Vec<String>> =
            self.read("SELECT lines FROM jobs WHERE number = ?", number)?;
        lines.into_iter().flatten().for_each(|line| job.progress.tell(line));
        if let Some(end) = ended {
            job.progress.end(serde_json::from_str(&end)?);
        }
        Ok(job)
    }

    /// Adds a job that was just sent, and gives it a number.
    pub fn add(
        &self,
        path: &Path,
        manifest: &Manifest,
        results: &Path,
        waits_for: &BTreeSet<u32>,
        options: &Options,
    ) -> Result<u32> {
        let (path, results) = (as_text(path)?, as_text(results)?);
        let manifest = serde_json::to_string(manifest)?;
        let waits_for = serde_json::to_string(waits_for)?;
        let only_on = serde_json::to_string(&options.only_on)?;
        let number = self.database().query_row(
            "INSERT INTO jobs
             (path, manifest, results, waits_for, only_on, units, settings, precedence)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING number",
            params![
                path,
                manifest,
                results,
                waits_for,
                only_on,
                options.units,
                serde_json::to_string(&options.settings)?,
                options.precedence
            ],
            |row| row.get(0),
        )?;
        Ok(number)
    }

    /// A job that had ended goes on, with this manifest and these options from now on.
    pub fn start_again(
        &self,
        job: u32,
        manifest: &Manifest,
        waits_for: &BTreeSet<u32>,
        options: &Options,
    ) -> Result<()> {
        let manifest = serde_json::to_string(manifest)?;
        let waits_for = serde_json::to_string(waits_for)?;
        let only_on = serde_json::to_string(&options.only_on)?;
        self.database().execute(
            "UPDATE jobs SET manifest = ?1, waits_for = ?2, only_on = ?3, units = ?4,
             precedence = ?5, settings = ?6,
             resumed_at = (SELECT count(DISTINCT round) FROM done WHERE job = ?7),
             ended = NULL, lines = NULL WHERE number = ?7",
            params![
                manifest,
                waits_for,
                only_on,
                options.units,
                options.precedence,
                serde_json::to_string(&options.settings)?,
                job
            ],
        )?;
        Ok(())
    }

    /// Only these machines may work on a job from now on, or all if there are none.
    pub fn choose_machines(&self, job: u32, only_on: &BTreeSet<NodeId>) -> Result<()> {
        let query = "UPDATE jobs SET only_on = ? WHERE number = ?";
        self.database().execute(query, params![serde_json::to_string(only_on)?, job])?;
        Ok(())
    }

    /// A job comes before all those with less precedence from now on.
    pub fn give_precedence(&self, job: u32, precedence: u32) -> Result<()> {
        let query = "UPDATE jobs SET precedence = ? WHERE number = ?";
        self.database().execute(query, params![precedence, job])?;
        Ok(())
    }

    pub fn remember_note(&self, job: u32, note: &Note) -> Result<()> {
        let query = "UPDATE jobs SET note = ? WHERE number = ?";
        self.database().execute(query, params![serde_json::to_string(note)?, job])?;
        Ok(())
    }

    /// Its results are about to be deleted.
    pub fn job_is_cleaned(&self, job: u32) -> Result<()> {
        self.database().execute("UPDATE jobs SET cleaned = 'true' WHERE number = ?", [job])?;
        Ok(())
    }

    /// Without its files too: if the job goes on one day, it reads them again.
    pub fn job_has_ended(&self, job: u32, end: &End, lines: &LastLines) -> Result<()> {
        let lines: Vec<&String> = lines.iter().collect();
        self.database().execute(
            "UPDATE jobs SET files = NULL, libraries = NULL, ended = ?, lines = ? WHERE number = ?",
            params![serde_json::to_string(end)?, serde_json::to_string(&lines)?, job],
        )?;
        Ok(())
    }

    pub fn forget(&self, job: u32) -> Result<()> {
        self.database().execute("DELETE FROM done WHERE job = ?", [job])?;
        self.database().execute("DELETE FROM jobs WHERE number = ?", [job])?;
        Ok(())
    }

    /// The scripts and inputs that a job has started with, if it got that far.
    pub fn files_of(&self, job: u32) -> Result<Option<Vec<UnitFile>>> {
        self.read("SELECT files FROM jobs WHERE number = ?", job)
    }

    pub fn remember_files(&self, job: u32, files: &[UnitFile]) -> Result<()> {
        self.database().execute(
            "UPDATE jobs SET files = ? WHERE number = ?",
            params![serde_json::to_string(files)?, job],
        )?;
        Ok(())
    }

    /// The libraries of a job that was left with another machine before it could start here.
    /// A newer version of one of them must not make what is done there useless.
    pub fn libraries_of(&self, job: u32) -> Result<Option<Vec<UnitFile>>> {
        self.read("SELECT libraries FROM jobs WHERE number = ?", job)
    }

    pub fn remember_libraries(&self, job: u32, files: &[UnitFile]) -> Result<()> {
        let query = "UPDATE jobs SET libraries = ? WHERE number = ?";
        self.database().execute(query, params![serde_json::to_string(files)?, job])?;
        Ok(())
    }

    /// How the units of a job shared its data when it began, if they did.
    pub fn division_of(&self, job: u32) -> Result<Option<String>> {
        let query = "SELECT divided FROM jobs WHERE number = ?";
        Ok(self.database().query_row(query, [job], |row| row.get(0))?)
    }

    pub fn remember_division(&self, job: u32, division: Option<String>) -> Result<()> {
        let query = "UPDATE jobs SET divided = ? WHERE number = ?";
        self.database().execute(query, params![division, job])?;
        Ok(())
    }

    /// What the last round has left, if one is over.
    pub fn state_of(&self, job: u32) -> Result<Option<UnitFile>> {
        self.read("SELECT state FROM jobs WHERE number = ?", job)
    }

    /// The state of this round has replaced that of an earlier one.
    pub fn remember_best(&self, job: u32, best: &BestRound) -> Result<()> {
        let query = "UPDATE jobs SET best = ? WHERE number = ?";
        self.database().execute(query, params![serde_json::to_string(best)?, job])?;
        Ok(())
    }

    /// The machine that goes on with a job while we are away, if there is one.
    pub fn keeper_of(&self, job: u32) -> Result<Option<Keeper>> {
        self.read("SELECT keeper FROM jobs WHERE number = ?", job)
    }

    pub fn remember_keeper(&self, job: u32, keeper: Option<&Keeper>) -> Result<()> {
        let keeper = keeper.map(serde_json::to_string).transpose()?;
        let query = "UPDATE jobs SET keeper = ? WHERE number = ?";
        self.database().execute(query, params![keeper, job])?;
        Ok(())
    }

    fn read<T: DeserializeOwned>(&self, query: &str, job: u32) -> Result<Option<T>> {
        let text: Option<String> = self.database().query_row(query, [job], |row| row.get(0))?;
        Ok(text.map(|text| serde_json::from_str(&text)).transpose()?)
    }

    /// Who did the units that are done, round by round.
    pub fn units_done(&self, job: u32) -> Result<Vec<BTreeMap<u32, NodeId>>> {
        let database = self.database();
        let mut query = database.prepare("SELECT round, unit, worker FROM done WHERE job = ?")?;
        let mut rows = query.query([job])?;
        let mut rounds = Vec::new();
        while let Some(row) = rows.next()? {
            let (round, unit, worker): (u32, u32, String) = row.try_into()?;
            let round = round as usize;
            rounds.resize(rounds.len().max(round + 1), BTreeMap::new());
            rounds[round].insert(unit, worker.parse()?);
        }
        Ok(rounds)
    }

    /// How much work the last unit was that each machine has done, in the rounds that had
    /// this number of units, or else in all of them. An earlier version of Mulo has not
    /// written it down.
    pub fn last_work(&self, job: u32, units: Option<u32>) -> Result<BTreeMap<NodeId, f64>> {
        let database = self.database();
        // Because of "max", all that is said of a worker comes from its last round.
        let mut query = database.prepare(
            "SELECT worker, work, max(round) FROM done WHERE job = ?1 AND work IS NOT NULL AND
             (?2 IS NULL OR round IN
              (SELECT round FROM done WHERE job = ?1 GROUP BY round HAVING count(*) = ?2))
             GROUP BY worker",
        )?;
        let mut rows = query.query(params![job, units])?;
        let mut work_on = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let (worker, work, _): (String, f64, u32) = row.try_into()?;
            work_on.insert(worker.parse()?, work);
        }
        Ok(work_on)
    }

    /// One of the units that do not depend on each other is done, and was this much
    /// work.
    pub fn unit_is_done(&self, job: u32, unit: u32, worker: NodeId, work: f64) -> Result<()> {
        self.database().execute(
            "INSERT OR REPLACE INTO done (job, round, unit, worker, work) VALUES (?, 0, ?, ?, ?)",
            params![job, unit, worker.to_string(), work],
        )?;
        Ok(())
    }

    /// The same unit has to be done again.
    pub fn unit_is_not_done(&self, job: u32, unit: u32) -> Result<()> {
        self.database().execute(
            "DELETE FROM done WHERE job = ? AND round = 0 AND unit = ?",
            params![job, unit],
        )?;
        Ok(())
    }

    /// All units of a round are done, by these workers and with so much work, and the
    /// next round starts from this state.
    pub fn round_is_over(
        &self,
        job: u32,
        round: u32,
        units: &[(NodeId, f64)],
        state: &UnitFile,
    ) -> Result<()> {
        let units = (0..).zip(units);
        let units = units.map(|(unit, &(worker, work))| DoneUnit { round, unit, worker, work });
        self.rounds_are_over(job, &units.collect::<Vec<_>>(), state, None)
    }

    /// Some rounds are over: these are all their units. The next round starts from this
    /// state. One of them may be the best so far. The diary never says only a part of this.
    pub fn rounds_are_over(
        &self,
        job: u32,
        units: &[DoneUnit],
        state: &UnitFile,
        best: Option<&BestRound>,
    ) -> Result<()> {
        let mut database = self.database();
        let change = database.transaction()?;
        for DoneUnit { round, unit, worker, work } in units {
            change.execute(
                "INSERT INTO done (job, round, unit, worker, work) VALUES (?, ?, ?, ?, ?)",
                params![job, round, unit, worker.to_string(), work],
            )?;
        }
        let best = best.map(serde_json::to_string).transpose()?;
        change.execute(
            "UPDATE jobs SET state = ?, best = coalesce(?, best) WHERE number = ?",
            params![serde_json::to_string(state)?, best, job],
        )?;
        Ok(change.commit()?)
    }

    fn database(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap()
    }
}

/// How a job shows the units of a round. It takes those that are missing at the
/// end for units still to do.
fn states_of(done_by: &BTreeMap<u32, NodeId>) -> Vec<UnitState> {
    let units = done_by.last_key_value().map_or(0, |(last, _)| last + 1);
    let state = |unit| match done_by.get(&unit) {
        Some(worker) => UnitState::DoneBy(*worker),
        None => UnitState::ToDo,
    };
    (0..units).map(state).collect()
}

fn as_text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("cannot write down the path {path:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::best::tests::goal;
    use crate::job_settings::JobSettings;
    use crate::jobs::tests::{INDEPENDENT, TRAINING, manifest};
    use crate::round::tests::someone;
    use crate::store::FileHash;

    fn file(path: &str) -> UnitFile {
        let hash: FileHash = "0".repeat(64).parse().unwrap();
        UnitFile { path: path.into(), hash, size: 5 }
    }

    /// Adds a job that may run anywhere.
    fn add(diary: &Diary, work: &str) -> u32 {
        let (path, results) = (Path::new("/a/job.toml"), Path::new("/a/results"));
        let options = Options::default();
        diary.add(path, &manifest(work), results, &BTreeSet::new(), &options).unwrap()
    }

    #[test]
    fn a_job_is_remembered_with_all_that_it_needs_to_go_on() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("jobs.sqlite");
        let (one, other) = (someone(1), someone(2));
        {
            let diary = Diary::open(&path).unwrap();
            let job = add(&diary, TRAINING);
            assert_eq!(diary.files_of(job).unwrap(), None);
            assert_eq!(diary.state_of(job).unwrap(), None);
            diary.remember_files(job, &[file("job/train.py")]).unwrap();
            diary.round_is_over(job, 0, &[(one, 2.5), (other, 3.0)], &file("state-a")).unwrap();
            diary.round_is_over(job, 1, &[(other, 3.5), (one, 2.0)], &file("state-b")).unwrap();
        }

        let diary = Diary::open(&path).unwrap();
        let [job] = diary.jobs().unwrap().try_into().ok().unwrap();
        assert_eq!((job.path, job.results), ("/a/job.toml".into(), "/a/results".into()));
        assert_eq!(job.manifest.limits.timeout.to_string(), "7m");
        let done = [[one, other], [other, one]].map(|workers| workers.map(UnitState::DoneBy));
        assert_eq!(job.progress.report().rounds, done);
        assert_eq!(job.progress.report().end, None);
        assert_eq!(diary.files_of(job.number).unwrap(), Some(vec![file("job/train.py")]));
        assert_eq!(diary.state_of(job.number).unwrap(), Some(file("state-b")));
        let last_work = |units| diary.last_work(job.number, units).unwrap();
        for units in [None, Some(2)] {
            assert_eq!(last_work(units), [(one, 2.0), (other, 3.5)].into());
        }
        assert_eq!(last_work(Some(1)), BTreeMap::new());
    }

    #[test]
    fn a_job_that_goes_on_after_its_end_reads_its_files_again() {
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let (job, end) = (add(&diary, TRAINING), End::Failed("no luck".into()));
        diary.remember_files(job, &[file("job/train.py")]).unwrap();
        diary.round_is_over(job, 0, &[(someone(1), 1.0); 2], &file("state")).unwrap();
        let said = ["round 0 is done, 2 to go", "waiting for pc"];
        let mut lines = LastLines::default();
        said.into_iter().for_each(|line| lines.add(line.into()));
        diary.job_has_ended(job, &end, &lines).unwrap();
        let ended = diary.job(job).unwrap();
        assert_eq!(ended.progress.report().end, Some(end));
        assert_eq!(ended.progress.report().lines.iter().collect::<Vec<_>>(), said);

        let more_rounds = TRAINING.replace("rounds = 3", "rounds = 5");
        let others = BTreeSet::from([7, 9]);
        let options = Options::default();
        diary.start_again(job, &manifest(&more_rounds), &others, &options).unwrap();
        let again = diary.job(job).unwrap();
        assert_eq!(again.describe(), "1 of 5 rounds done");
        assert!(again.progress.report().lines.is_empty(), "they are about the time before");
        assert_eq!(again.waits_for, others);
        assert_eq!(diary.files_of(job).unwrap(), None);
    }

    #[test]
    fn the_best_round_is_remembered_until_the_job_looks_for_something_else() {
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let looking_for = |goal: &str| manifest(&format!("{TRAINING}\nbest = \"{goal}\""));
        let job = add(&diary, &format!("{TRAINING}\nbest = \"lowest loss\""));
        let best_now = || diary.job(job).unwrap().progress.report().best.clone();
        assert_eq!(best_now(), None);

        let best = BestRound { round: 7, goal: goal("lowest loss"), value: 0.125 };
        diary.remember_best(job, &best).unwrap();
        assert_eq!(best_now(), Some(best));
        let go_on = |manifest: Manifest| {
            diary.start_again(job, &manifest, &BTreeSet::new(), &Options::default()).unwrap();
        };
        go_on(looking_for("highest accuracy"));
        assert_eq!(best_now(), None);
        go_on(manifest(TRAINING));
        assert_eq!(best_now(), None);
    }

    #[test]
    fn a_job_keeps_what_its_owner_has_chosen_until_they_choose_again() {
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let (path, manifest) = (Path::new("/a/path"), manifest(TRAINING));
        let (one, two) = (BTreeSet::from([someone(1)]), BTreeSet::from([someone(2), someone(3)]));
        let no_other = BTreeSet::new();
        let rate = |rate: &str| JobSettings::from([("rate".into(), rate.into())]);
        let options = |(only_on, units, precedence, settings): &(_, _, _, JobSettings)| {
            let (only_on, settings) = (BTreeSet::clone(only_on), settings.clone());
            Options { only_on, units: *units, settings, precedence: *precedence }
        };
        let at_first = (one, Some(1), 4, rate("0.1"));
        let job = diary.add(path, &manifest, path, &no_other, &options(&at_first)).unwrap();
        let chosen = || {
            let job = diary.job(job).unwrap();
            let precedence = *job.precedence.borrow();
            (job.only_on(), job.units, precedence, job.settings)
        };
        assert_eq!(chosen(), at_first);
        for later in
            [(two.clone(), Some(3), 0, rate("0.2")), (BTreeSet::new(), None, 2, JobSettings::new())]
        {
            diary.start_again(job, &manifest, &no_other, &options(&later)).unwrap();
            assert_eq!(chosen(), later);
        }
        diary.choose_machines(job, &two).unwrap();
        diary.give_precedence(job, 7).unwrap();
        assert_eq!(chosen(), (two, None, 7, JobSettings::new()));
    }

    #[test]
    fn the_jobs_in_a_diary_of_an_earlier_version_run_anywhere_and_divide_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("jobs.sqlite");
        let diary = Diary::open(&path).unwrap();
        let job = add(&diary, TRAINING);
        diary.unit_is_done(job, 0, someone(1), 1.0).unwrap();
        drop(diary);
        let earlier = Connection::open(&path).unwrap();
        for column in LATER_COLUMNS {
            earlier.execute_batch(&format!("ALTER TABLE jobs DROP COLUMN {column}")).unwrap();
        }
        earlier.execute_batch("ALTER TABLE done DROP COLUMN work").unwrap();
        for unit in 1..3 {
            let diary = Diary::open(&path).unwrap();
            assert_eq!(diary.units_done(job).unwrap()[0].len() as u32, unit);
            diary.unit_is_done(job, unit, someone(2), 5.0).unwrap();
            let known = BTreeMap::from([(someone(2), 5.0)]);
            assert_eq!(diary.last_work(job, None).unwrap(), known, "it did not say the first");
            let job_now = diary.job(job).unwrap();
            assert!(job_now.may_run_on(someone(1)) && job_now.waits_for.is_empty());
            assert_eq!(job_now.units, None);
            assert_eq!(diary.division_of(job).unwrap(), None);
        }
    }

    #[test]
    fn a_unit_that_has_to_be_done_again_is_no_longer_done() {
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let job = add(&diary, INDEPENDENT);
        for unit in 0..3 {
            diary.unit_is_done(job, unit, someone(1), 1.0).unwrap();
        }
        diary.unit_is_not_done(job, 1).unwrap();
        diary.unit_is_done(job, 2, someone(2), 1.0).unwrap();
        let done = BTreeMap::from([(0, someone(1)), (2, someone(2))]);
        assert_eq!(diary.units_done(job).unwrap(), [done]);
        let shown = diary.job(job).unwrap().describe();
        assert_eq!(shown, "2 of 4 units done");
    }

    #[test]
    fn a_job_that_is_forgotten_leaves_nothing_behind() {
        let diary = Diary::open(Path::new(":memory:")).unwrap();
        let old = add(&diary, INDEPENDENT);
        diary.unit_is_done(old, 0, someone(1), 1.0).unwrap();
        diary.forget(old).unwrap();
        assert!(diary.jobs().unwrap().is_empty() && diary.units_done(old).unwrap().is_empty());
        assert_eq!(add(&diary, INDEPENDENT), old + 1, "a number is never used twice");
    }
}
