//! Saves what makes a node this one and no other, and brings it back after its
//! disk has broken or on a new computer.
//!
//! That is its secret key, the choices of its owner, and its ledger. The rest is
//! not worth saving: a node finds it out again, or its owner has it already.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::Local;
use rusqlite::Connection;
use tempfile::{NamedTempFile, TempDir};

use crate::ledger::{Ledger, TrustedNode};
use crate::net::{NodeId, names};
use crate::node::{create_private_folder, lock, open_identity, read_or_create_key};
use crate::settings::Settings;

const KEY: &str = "identity.key";
const SETTINGS: &str = "settings.toml";
const LEDGER: &str = "ledger.sqlite";
/// A backup is a tar with these files, after their checksums.
const FILES: [&str; 3] = [KEY, SETTINGS, LEDGER];
/// Backups can lie on a cheap stick for years. With a single wrong bit in its key,
/// a node would come back as another one, and nobody would know why.
const CHECKSUMS: &str = "checksums";

/// A node that was brought back.
pub struct Restored {
    pub id: NodeId,
    pub name: String,
    pub trusted: Vec<TrustedNode>,
    /// Where the node is that was in the same place before, if there was one.
    pub earlier: Option<PathBuf>,
}

/// Saves the node that lives in this folder, which may be running. An older
/// backup of the same node gives way to the new one, but nothing else does.
pub fn save(node: &Path, backup: &Path) -> Result<()> {
    ensure!(is_node(node), "there is no node in {}", node.display());
    ensure!(
        !backup.exists() || is_backup_of(node, backup),
        "{} is already there, and is no backup of this node: choose another name",
        backup.display()
    );
    // If something is damaged, its owner should hear it now.
    open_identity(node)?;
    Settings::load(node)?;

    let copies = tempfile::tempdir()?;
    let copy_of = |file| copies.path().join(file);
    for file in [KEY, SETTINGS] {
        fs::copy(node.join(file), copy_of(file))?;
    }
    // The node may be writing in its ledger right now, so SQLite has to copy it.
    let ledger = copy_of(LEDGER);
    Connection::open(node.join(LEDGER))?
        .execute("VACUUM INTO ?", [ledger.to_str().context("a path has unusual characters")?])?;
    fs::write(copy_of(CHECKSUMS), checksums_of(copies.path())?)?;

    let folder = backup.parent().context("a backup is a file in some folder")?;
    let cannot_write = || format!("cannot write in {}", folder.display());
    // Only its owner can read a file like this. If anything goes wrong it
    // disappears, and the older backup is still there.
    let file = NamedTempFile::new_in(folder).with_context(cannot_write)?;
    let mut archive = tar::Builder::new(file);
    for file in [CHECKSUMS].into_iter().chain(FILES) {
        archive.append_path_with_name(copy_of(file), file)?;
    }
    let file = archive.into_inner().with_context(cannot_write)?;
    file.as_file().sync_all().with_context(cannot_write)?;
    ensure!(is_backup_of(node, file.path()), "the backup cannot be read again: try once more");
    file.persist(backup).with_context(cannot_write)?;
    Ok(())
}

/// How to call a backup that is made now, such as `mulo-laptop-2026-12-26.tar`.
pub fn usual_name(node: &Path) -> Result<String> {
    ensure!(is_node(node), "there is no node in {}", node.display());
    let (key, _) = open_identity(node)?;
    let name = names::clean(&Settings::load(node)?.name, key.public());
    let name = name.replace(|letter: char| !letter.is_alphanumeric(), "-");
    Ok(format!("mulo-{name}-{}.tar", Local::now().date_naive()))
}

/// Brings back the node that was saved in this file. It takes the place of the
/// one in this folder, which must not be running.
pub fn restore(backup: &Path, node: &Path) -> Result<Restored> {
    create_private_folder(node)?;
    let _alone = lock(node)?;
    let unpacked = unpack(backup, node)
        .with_context(|| format!("{} is no backup of a node", backup.display()))?;
    let (key, ledger) = open_identity(unpacked.path())?;
    let id = key.public();
    // Others may have read receipts that are newer than the backup.
    ledger.sign_totals()?;
    let trusted = ledger.trusted_nodes()?;
    drop(ledger);

    // Nothing has changed until here, and now nothing can go wrong any more.
    let earlier = move_aside(node)?;
    for file in FILES {
        fs::rename(unpacked.path().join(file), node.join(file))?;
    }
    let name = names::clean(&Settings::load(node)?.name, id);
    Ok(Restored { id, name, trusted, earlier })
}

/// Whether a node has already lived in this folder.
fn is_node(folder: &Path) -> bool {
    FILES.iter().all(|file| folder.join(file).exists())
}

fn is_backup_of(node: &Path, backup: &Path) -> bool {
    let key = |folder: &Path| fs::read(folder.join(KEY)).ok();
    unpack(backup, &std::env::temp_dir()).is_ok_and(|unpacked| key(unpacked.path()) == key(node))
}

/// Unpacks a backup in a new folder inside this one, and checks that nothing is
/// missing or damaged. The new folder disappears when nobody needs it any more.
fn unpack(backup: &Path, place: &Path) -> Result<TempDir> {
    let folder = TempDir::new_in(place)?;
    let mut archive = tar::Archive::new(File::open(backup)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        // With names of our own, nothing can end up in another place.
        let path = entry.path()?.into_owned();
        let mut names = [CHECKSUMS].into_iter().chain(FILES);
        let name = names.find(|name| path == Path::new(name));
        let name = name.with_context(|| format!("{} is not part of one", path.display()))?;
        let mut options = fs::OpenOptions::new();
        let mut file =
            options.write(true).create_new(true).mode(0o600).open(folder.path().join(name))?;
        io::copy(&mut entry, &mut file)?;
    }
    ensure!(is_node(folder.path()), "something is missing");
    let checksums = folder.path().join(CHECKSUMS);
    // The first backups had none.
    if checksums.exists() {
        let are_right = fs::read(checksums)? == checksums_of(folder.path())?.into_bytes();
        ensure!(are_right, "it is damaged: something in it has changed since it was saved");
    }
    let key = read_or_create_key(folder.path())?;
    Settings::load(folder.path())?;
    Ledger::open(&folder.path().join(LEDGER), key).context("the ledger is damaged")?;
    Ok(folder)
}

/// The hash of each file that makes the node in this folder, in the format of the
/// program `b3sum`.
fn checksums_of(folder: &Path) -> Result<String> {
    let line = |file| Ok(format!("{}  {file}\n", blake3::hash(&fs::read(folder.join(file))?)));
    FILES.into_iter().map(line).collect()
}

/// Moves the node that is here out of the way. Returns where it is now, if there
/// was one.
fn move_aside(node: &Path) -> Result<Option<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(node)? {
        let name = entry?.file_name();
        // After a crash there may be another file of SQLite next to the ledger.
        // It would spoil the one that is about to come here.
        if FILES.iter().any(|file| name.to_string_lossy().starts_with(file)) {
            files.push(name);
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    let place = node.join(Local::now().format("earlier-%Y-%m-%d-%H-%M-%S").to_string());
    fs::DirBuilder::new().mode(0o700).create(&place)?;
    for file in files {
        fs::rename(node.join(&file), place.join(&file))?;
    }
    Ok(Some(place))
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::round::tests::someone;

    /// A place for a node called `pc`, and for its backup.
    struct Disk {
        folder: TempDir,
    }

    impl Disk {
        fn new() -> Disk {
            let disk = Disk { folder: tempfile::tempdir().unwrap() };
            fs::create_dir(disk.node()).unwrap();
            disk
        }

        fn with_a_node() -> Disk {
            let disk = Disk::new();
            let settings = Settings::load(&disk.node()).unwrap();
            Settings { name: "pc".into(), ..settings }.save(&disk.node()).unwrap();
            disk.ledger().trust(someone(1), "friend", None).unwrap();
            disk.ledger().record_received(someone(1), 100.0).unwrap();
            disk
        }

        fn node(&self) -> PathBuf {
            self.folder.path().join("node")
        }

        fn backup(&self) -> PathBuf {
            self.folder.path().join("backup.tar")
        }

        fn ledger(&self) -> Ledger {
            open_identity(&self.node()).unwrap().1
        }

        fn key(&self) -> Vec<u8> {
            fs::read(self.node().join(KEY)).unwrap()
        }
    }

    #[test]
    fn a_node_comes_back_as_it_was() {
        let (old, new) = (Disk::with_a_node(), Disk::new());
        save(&old.node(), &old.backup()).unwrap();
        let restored = restore(&old.backup(), &new.node()).unwrap();
        assert_eq!((restored.name.as_str(), restored.earlier), ("pc", None));
        assert_eq!(restored.trusted, old.ledger().trusted_nodes().unwrap());
        assert_eq!(new.key(), old.key());
        assert_eq!(Settings::load(&new.node()).unwrap(), Settings::load(&old.node()).unwrap());
        let history = |disk: &Disk| disk.ledger().history(someone(1)).unwrap();
        assert_eq!(history(&new), history(&old));
    }

    /// Whoever has it can pass for this node.
    #[test]
    fn only_its_owner_can_read_a_backup() {
        let disk = Disk::with_a_node();
        save(&disk.node(), &disk.backup()).unwrap();
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(disk.backup()), 0o600);
        let new = Disk::new();
        restore(&disk.backup(), &new.node()).unwrap();
        assert_eq!(mode(new.node().join(KEY)), 0o600);
    }

    #[test]
    fn a_backup_takes_the_place_of_an_older_one_but_of_nothing_else() {
        let (pc, laptop) = (Disk::with_a_node(), Disk::with_a_node());
        save(&pc.node(), &pc.backup()).unwrap();
        pc.ledger().record_received(someone(1), 7.0).unwrap();
        save(&pc.node(), &pc.backup()).unwrap();
        let new = Disk::new();
        restore(&pc.backup(), &new.node()).unwrap();
        assert_eq!(new.ledger().history(someone(1)).unwrap().received, 107.0);

        let script = pc.folder.path().join("train.py");
        fs::write(&script, "import torch").unwrap();
        for (node, taken) in [(&pc, script.clone()), (&laptop, pc.backup())] {
            let before = fs::read(&taken).unwrap();
            let error = save(&node.node(), &taken).unwrap_err().to_string();
            assert!(error.contains("is already there"), "{error}");
            assert_eq!(fs::read(&taken).unwrap(), before);
        }
    }

    #[test]
    fn the_node_that_was_there_before_is_not_lost() {
        let (pc, laptop) = (Disk::with_a_node(), Disk::with_a_node());
        save(&pc.node(), &pc.backup()).unwrap();
        let (key, journal) = (laptop.key(), "ledger.sqlite-journal");
        fs::write(laptop.node().join(journal), "left by a crash").unwrap();
        let earlier = restore(&pc.backup(), &laptop.node()).unwrap().earlier.unwrap();
        assert_eq!(laptop.key(), pc.key());
        assert_eq!(fs::read(earlier.join(KEY)).unwrap(), key);
        assert!(earlier.join(journal).exists() && !laptop.node().join(journal).exists());
    }

    #[test]
    fn a_node_that_is_running_cannot_be_replaced() {
        let disk = Disk::with_a_node();
        save(&disk.node(), &disk.backup()).unwrap();
        let _running = lock(&disk.node()).unwrap();
        let error = restore(&disk.backup(), &disk.node()).err().unwrap().to_string();
        assert!(error.starts_with("a node is already running in "), "{error}");
    }

    #[test]
    fn whatever_is_not_a_whole_backup_changes_nothing() {
        let (pc, laptop) = (Disk::with_a_node(), Disk::with_a_node());
        save(&pc.node(), &pc.backup()).unwrap();
        let whole = fs::read(pc.backup()).unwrap();
        let mut damaged = whole.clone();
        // This is where the ledger is, after a small key and a page of settings.
        let middle = damaged.len() / 2;
        damaged[middle..middle + 4096].fill(0xff);
        let with_a_path_that_leads_out = {
            let mut archive = tar::Builder::new(Vec::new());
            let mut header = tar::Header::new_gnu();
            header.as_mut_bytes()[..9].copy_from_slice(b"../secret");
            header.set_size(0);
            header.set_cksum();
            archive.append(&header, io::empty()).unwrap();
            archive.into_inner().unwrap()
        };
        let half = whole[..whole.len() / 2].to_vec();
        let key = laptop.key();
        let restore = || restore(&laptop.backup(), &laptop.node()).err().unwrap().to_string();
        for bytes in [b"a text".to_vec(), Vec::new(), half, damaged, with_a_path_that_leads_out] {
            fs::write(laptop.backup(), &bytes).unwrap();
            // For an instant, a program that another test starts holds the lock of the last
            // attempt too.
            let mut attempts = iter::repeat_with(restore);
            let error = attempts.find(|error| !error.contains("already running")).unwrap();
            assert!(error.ends_with("is no backup of a node"), "{error}");
            assert_eq!(laptop.key(), key);
        }
        assert!(!laptop.folder.path().join("secret").exists());
        assert_eq!(fs::read_dir(laptop.node()).unwrap().count(), 3, "nothing is left behind");
    }

    /// Any 32 bytes are the key of some node.
    #[test]
    fn a_key_with_a_wrong_bit_does_not_bring_back_another_node() {
        let (pc, new) = (Disk::with_a_node(), Disk::new());
        save(&pc.node(), &pc.backup()).unwrap();
        let mut bytes = fs::read(pc.backup()).unwrap();
        let place = bytes.windows(32).position(|part| part == pc.key()).unwrap();
        bytes[place] ^= 1;
        fs::write(pc.backup(), bytes).unwrap();
        let error = format!("{:#}", restore(&pc.backup(), &new.node()).err().unwrap());
        assert!(error.contains("it is damaged"), "{error}");
        assert!(!new.node().join(KEY).exists());
    }

    #[test]
    fn a_backup_from_before_there_were_checksums_is_still_good() {
        let (pc, new) = (Disk::with_a_node(), Disk::new());
        drop(pc.ledger());
        let mut archive = tar::Builder::new(File::create(pc.backup()).unwrap());
        for file in FILES {
            archive.append_path_with_name(pc.node().join(file), file).unwrap();
        }
        archive.into_inner().unwrap();
        restore(&pc.backup(), &new.node()).unwrap();
        assert_eq!(new.key(), pc.key());
    }

    /// Otherwise its owner would find out on the day when the backup is needed.
    #[test]
    fn a_damaged_node_is_not_saved() {
        for (file, advice) in [(SETTINGS, "correct it"), (LEDGER, "mulo restore")] {
            let disk = Disk::with_a_node();
            let path = disk.node().join(file);
            fs::write(&path, "broken ".repeat(100)).unwrap();
            let error = save(&disk.node(), &disk.backup()).unwrap_err().to_string();
            assert!(error.contains(&*path.to_string_lossy()), "{error}");
            assert!(error.contains(advice), "{error}");
            assert!(!disk.backup().exists());
        }
    }

    #[test]
    fn a_folder_without_a_node_has_nothing_to_save() {
        let disk = Disk::new();
        let error = save(&disk.node(), &disk.backup()).unwrap_err().to_string();
        assert!(error.starts_with("there is no node in "), "{error}");
        assert!(!disk.backup().exists());
    }
}
