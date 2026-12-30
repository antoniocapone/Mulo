//! Remembers on the disk the trainings that others have left here.
//!
//! A requester may be away for days, and this machine may start again in the meantime.
//! The notebook says how far each training had got, so that it goes on from there, and
//! which files the requester still has to collect. The files themselves are in the store.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use tracing::warn;

use crate::errands::{Progress, RoundDone};
use crate::files;
use crate::job::WorkUnit;
use crate::net::NodeId;

const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS errands (
        requester TEXT NOT NULL,
        job       TEXT NOT NULL,  -- what the requester calls it
        unit      TEXT NOT NULL,  -- the round that it began with here, and how to go on
        progress  TEXT NOT NULL,  -- how far it has got since then
        PRIMARY KEY (requester, job)
    );
    -- What the requester may not have yet. There may be thousands of rounds, so each of
    -- them is only written when it changes.
    CREATE TABLE IF NOT EXISTS rounds (
        requester TEXT NOT NULL,
        job       TEXT NOT NULL,
        round     INTEGER NOT NULL,
        done      TEXT NOT NULL,
        PRIMARY KEY (requester, job, round)
    );
";

pub struct Notebook(Mutex<Connection>);

/// A training as it was when the node stopped.
pub struct Note {
    pub requester: NodeId,
    pub unit: WorkUnit,
    pub progress: Progress,
    pub done: Vec<RoundDone>,
}

impl Notebook {
    pub fn open(path: &Path) -> Result<Notebook> {
        let database = files::open_database(path, TABLES).with_context(|| {
            format!(
                "cannot read {}: delete it if others can do without what this machine has done \
                 for them while they were away",
                path.display()
            )
        })?;
        Ok(Notebook(Mutex::new(database)))
    }

    /// All trainings that are here. If another version of Mulo has written one in a way
    /// that we do not understand, it goes away.
    pub fn read(&self) -> Result<Vec<Note>> {
        let database = self.0.lock().unwrap();
        let mut query = database.prepare("SELECT requester, job, unit, progress FROM errands")?;
        let rows =
            query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
        let (mut notes, mut damaged) = (Vec::new(), Vec::new());
        for row in rows {
            let (requester, job, unit, progress): (String, String, String, String) = row?;
            let understand = || {
                anyhow::Ok(Note {
                    requester: requester.parse()?,
                    unit: serde_json::from_str(&unit)?,
                    progress: serde_json::from_str(&progress)?,
                    done: rounds_of(&database, &requester, &job)?,
                })
            };
            match understand() {
                Ok(note) => notes.push(note),
                Err(error) => {
                    warn!("cannot go on with a training of {requester}: {error:#}");
                    damaged.push((requester, job));
                }
            }
        }
        damaged.iter().try_for_each(|(requester, job)| erase(&database, requester, job))?;
        Ok(notes)
    }

    /// Writes how far a training has got. These rounds are new, or have changed. Those that
    /// the requester has can go.
    pub fn write<'a>(
        &self,
        requester: NodeId,
        unit: &WorkUnit,
        progress: &Progress,
        changed: impl IntoIterator<Item = &'a RoundDone>,
    ) -> Result<()> {
        let mut database = self.0.lock().unwrap();
        let change = database.transaction()?;
        let (requester, job) = (requester.to_string(), &unit.job);
        let progress_now = serde_json::to_string(progress)?;
        let known = change.execute(
            "UPDATE errands SET progress = ? WHERE requester = ? AND job = ?",
            params![progress_now, requester, job],
        )?;
        if known == 0 {
            change.execute(
                "INSERT INTO errands (requester, job, unit, progress) VALUES (?, ?, ?, ?)",
                params![requester, job, serde_json::to_string(unit)?, progress_now],
            )?;
        }
        change.execute(
            "DELETE FROM rounds WHERE requester = ? AND job = ? AND round < ?",
            params![requester, job, progress.first_unknown],
        )?;
        for done in changed {
            change.execute(
                "INSERT OR REPLACE INTO rounds (requester, job, round, done) VALUES (?, ?, ?, ?)",
                params![requester, job, done.round, serde_json::to_string(done)?],
            )?;
        }
        Ok(change.commit()?)
    }

    /// Nobody needs this training here any more.
    pub fn erase(&self, requester: NodeId, job: &str) -> Result<()> {
        erase(&self.0.lock().unwrap(), &requester.to_string(), job)
    }
}

fn erase(database: &Connection, requester: &str, job: &str) -> Result<()> {
    let change = database.unchecked_transaction()?;
    for table in ["errands", "rounds"] {
        let query = format!("DELETE FROM {table} WHERE requester = ? AND job = ?");
        change.execute(&query, [requester, job])?;
    }
    Ok(change.commit()?)
}

fn rounds_of(database: &Connection, requester: &str, job: &str) -> Result<Vec<RoundDone>> {
    let query = "SELECT done FROM rounds WHERE requester = ? AND job = ? ORDER BY round";
    let mut query = database.prepare(query)?;
    let rows = query.query_map([requester, job], |row| row.get::<_, String>(0))?;
    rows.map(|done| Ok(serde_json::from_str(&done?)?)).collect()
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    fn notebook() -> (TempDir, Notebook) {
        let folder = tempfile::tempdir().unwrap();
        let notebook = Notebook::open(&folder.path().join("errands.sqlite")).unwrap();
        (folder, notebook)
    }

    fn unit(job: &str) -> WorkUnit {
        let needs =
            json!({"image": "mulo/torch:cpu", "libraries": null, "files": "0B", "limits": {}});
        serde_json::from_value(json!({
            "job": job, "unit": 0, "units": 1, "round": 2, "seed": 0, "needs": needs,
            "run": ["python"], "files": [],
            "errand": {"rounds": 9, "state": "state.safetensors"},
        }))
        .unwrap()
    }

    fn progress(round: u32, first_unknown: u32) -> Progress {
        serde_json::from_value(json!({
            "round": round, "state": null, "search": null, "first_unknown": first_unknown,
            "failures": 0, "problem": null, "is_over": false, "alone_since": null, "place": 0,
        }))
        .unwrap()
    }

    fn round(round: u32, results: Value) -> RoundDone {
        let printed = json!({"path": "printed", "hash": "0".repeat(64), "size": 1});
        serde_json::from_value(json!({
            "round": round, "machine": {"device": "cpu", "kind": "test", "speed": 1.0},
            "results": results, "seconds": 1.0, "printed": printed,
        }))
        .unwrap()
    }

    #[test]
    fn a_training_is_read_back_as_it_was_written() {
        let (folder, notebook) = notebook();
        let [ours, theirs] = [1, 2].map(|_| SecretKey::generate().public());
        let state = json!([{"path": "state.safetensors", "hash": "1".repeat(64), "size": 9}]);
        let (first, second) = (round(2, state), round(3, json!([])));
        notebook.write(ours, &unit("unet"), &progress(3, 2), [&first]).unwrap();
        // Two requesters may call their trainings the same.
        notebook.write(theirs, &unit("unet"), &progress(3, 2), [&first]).unwrap();
        // A later network has taken the place of the first one.
        let first = round(2, json!([]));
        notebook.write(ours, &unit("unet"), &progress(4, 2), [&first, &second]).unwrap();
        notebook.erase(theirs, "unet").unwrap();
        drop(notebook);

        let notebook = Notebook::open(&folder.path().join("errands.sqlite")).unwrap();
        let notes = notebook.read().unwrap();
        let [note] = notes.as_slice() else { panic!("there should be one: {}", notes.len()) };
        assert_eq!((note.requester, note.unit.job.as_str()), (ours, "unet"));
        assert_eq!(note.progress, progress(4, 2));
        assert_eq!(note.done, [first, second.clone()]);

        // The requester has the first of them now.
        notebook.write(ours, &unit("unet"), &progress(4, 3), []).unwrap();
        assert_eq!(notebook.read().unwrap()[0].done, [second]);
    }

    /// The others must go on, and it must not come back every time that the node starts.
    #[test]
    fn a_note_that_makes_no_sense_goes_away() {
        let (_folder, notebook) = notebook();
        let requester = SecretKey::generate().public();
        for job in ["good", "damaged"] {
            notebook.write(requester, &unit(job), &progress(3, 2), []).unwrap();
        }
        let damage = "UPDATE errands SET progress = '{\"round\": 3}' WHERE job = 'damaged'";
        notebook.0.lock().unwrap().execute(damage, []).unwrap();
        let count = || {
            let database = notebook.0.lock().unwrap();
            let count = "SELECT COUNT(*) FROM errands";
            database.query_row(count, [], |row| row.get::<_, u32>(0)).unwrap()
        };
        assert_eq!(count(), 2);
        let notes = notebook.read().unwrap();
        assert_eq!((notes.len(), notes[0].unit.job.as_str(), count()), (1, "good", 1));
    }
}
