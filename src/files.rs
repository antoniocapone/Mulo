//! Writes and opens the files that a node cannot do without: its key, its
//! settings, its ledger and its diary.
//!
//! The power can be cut at any moment, disks fill up, and now and then they break.
//! Nothing may be left half written, and damage must not go unnoticed.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use tempfile::NamedTempFile;

/// Writes a file in one go. Until the new one is whole on the disk, the old one is
/// still there. Only our owner can read it.
pub fn write(path: &Path, content: &[u8]) -> Result<()> {
    let write = || {
        let folder = path.parent().context("a file needs a folder")?;
        let mut file = NamedTempFile::new_in(folder)?;
        file.write_all(content)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        anyhow::Ok(())
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

/// Opens one of the SQLite databases of a node, or makes it with these tables.
/// Fails if it is damaged: otherwise the node would find out later, in the middle
/// of something else.
pub fn open_database(path: &Path, tables: &str) -> Result<Connection> {
    let database = Connection::open(path)?;
    let state: String = database.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    ensure!(state == "ok", "{state}");
    database.execute_batch(tables)?;
    Ok(database)
}

/// Adds the columns that an earlier version did not know, for values of this kind. They
/// have none yet.
pub fn add_columns(database: &Connection, table: &str, kind: &str, columns: &[&str]) -> Result<()> {
    for column in columns {
        if database.prepare(&format!("SELECT {column} FROM {table}")).is_err() {
            database.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// The other name of the old file shows what was still there meanwhile.
    #[test]
    fn a_new_file_leaves_the_old_one_whole() {
        let folder = tempfile::tempdir().unwrap();
        let (file, old) = (folder.path().join("settings"), folder.path().join("old"));
        write(&file, b"cpus = 1").unwrap();
        fs::hard_link(&file, &old).unwrap();
        write(&file, b"cpus = 2").unwrap();
        assert_eq!([&file, &old].map(|path| fs::read(path).unwrap()), [b"cpus = 2", b"cpus = 1"]);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2, "nothing is left behind");
    }

    #[test]
    fn a_damaged_database_does_not_open() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("numbers.sqlite");
        let open = || open_database(&path, "CREATE TABLE IF NOT EXISTS numbers (number TEXT)");
        let numbers = open().unwrap();
        for number in 0..1000 {
            numbers.execute("INSERT INTO numbers VALUES (?)", [format!("{number:0100}")]).unwrap();
        }
        drop(numbers);
        assert!(open().is_ok());

        let good = fs::read(&path).unwrap();
        let mut damaged = good.clone();
        let middle = damaged.len() / 2;
        damaged[middle..middle + 4096].fill(0);
        for bytes in [damaged, good[..middle].to_vec(), b"a text".repeat(100)] {
            fs::write(&path, bytes).unwrap();
            assert!(open().is_err());
        }
    }
}
