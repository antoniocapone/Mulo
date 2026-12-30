//! Keeps files by their content, so that nothing is stored or sent twice.
//!
//! A file is named after the BLAKE3 hash of its content. When two nodes mention
//! the same hash they mean exactly the same file, and a file that was altered on
//! the way, or damaged by an old disk, is recognised.
//!
//! These are only copies, and many of them belong to others. So they are deleted
//! when there is no room, and in any case when nobody uses them for a week.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::spawn_blocking;
use tokio::time::sleep;
use tracing::{info, warn};

use crate::job::UnitFile;
use crate::quantity::{Size, count};

/// Whoever sends a file for a job does not want to leave it here for ever.
const TIME_TO_FORGET: Duration = Duration::from_secs(7 * 24 * 3600);
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(10 * 60);

/// The name of a file: a fingerprint of its content.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FileHash(blake3::Hash);

pub struct Store {
    folder: PathBuf,
    limit: Mutex<Size>,
    reserved: Arc<Mutex<Reserved>>,
    /// The files that came after the node started, or that it has read since then.
    /// The disk may have damaged the others.
    known: Mutex<HashSet<FileHash>>,
    /// Held by the unit that is receiving files, because others may need them
    /// too.
    pub arrivals: tokio::sync::Mutex<()>,
}

/// How many reservations mention each file. Its size is what others say, so it
/// may have several.
type Reserved = HashMap<(FileHash, u64), usize>;

/// As long as this exists, its files are not deleted to make room for others.
pub struct Reservation {
    files: Vec<(FileHash, u64)>,
    reserved: Arc<Mutex<Reserved>>,
}

/// A file that nobody is using. Those that have waited for longest come first.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct UnusedFile {
    last_use: SystemTime,
    size: u64,
    path: PathBuf,
}

/// The files in use would take more than our owner allows.
#[derive(Debug)]
pub struct OverTheLimit {
    in_use: u64,
    limit: Size,
}

/// Deletes what nobody uses any more, for as long as the node runs.
pub async fn watch(store: &Store) {
    loop {
        // When the node starts, its jobs need a moment to find their files again.
        sleep(TIME_BETWEEN_LOOKS).await;
        match store.delete_forgotten() {
            Ok(0) => {}
            Ok(files) => info!("deleted {} that nobody has used for a week", count(files, "file")),
            Err(error) => warn!("cannot delete the files that nobody uses: {error:#}"),
        }
    }
}

impl Store {
    /// Opens the store in a folder that nobody else is using.
    pub fn open(folder: PathBuf, limit: Size) -> Result<Store> {
        fs::create_dir_all(&folder)
            .with_context(|| format!("cannot create the folder {}", folder.display()))?;
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            // Someone was writing this file when the node crashed.
            if entry.file_name().to_string_lossy().starts_with(".tmp") {
                fs::remove_file(entry.path())?;
            }
        }
        let limit = Mutex::new(limit);
        let (reserved, known, arrivals) = Default::default();
        Ok(Store { folder, limit, reserved, known, arrivals })
    }

    pub fn set_limit(&self, limit: Size) {
        *self.limit.lock().unwrap() = limit;
    }

    /// Fails if so many bytes can never be in use together.
    pub fn check_room_for(&self, in_use: u64) -> Result<(), OverTheLimit> {
        let limit = *self.limit.lock().unwrap();
        if in_use <= limit.0 { Ok(()) } else { Err(OverTheLimit { in_use, limit }) }
    }

    pub fn path(&self, hash: FileHash) -> PathBuf {
        self.folder.join(hash.to_string())
    }

    /// Whether the file is here, and whole. A power cut may leave a file too short,
    /// and an old disk may change it. So what was here before the node started is
    /// read once, which takes half a second for each GB.
    pub fn has(&self, file: &UnitFile) -> bool {
        let path = self.path(file.hash);
        let is_complete = fs::metadata(&path).is_ok_and(|details| details.len() == file.size);
        if !is_complete || self.known.lock().unwrap().contains(&file.hash) {
            return is_complete;
        }
        let is_right = hash_of(&path).is_ok_and(|(hash, _)| hash == file.hash);
        if is_right {
            self.known.lock().unwrap().insert(file.hash);
        }
        is_right
    }

    /// Returns those of these files that are not here, each of them once. There may
    /// be a lot to read, so everything else goes on in the meantime.
    pub async fn find_missing(self: &Arc<Store>, files: &[UnitFile]) -> Result<Vec<UnitFile>> {
        let (store, mut files) = (self.clone(), files.to_vec());
        let look = move || {
            let mut seen = HashSet::new();
            files.retain(|file| !store.has(file) && seen.insert(file.hash));
            files
        };
        Ok(spawn_blocking(look).await?)
    }

    pub fn read(&self, hash: FileHash) -> Result<Vec<u8>> {
        fs::read(self.path(hash)).with_context(|| format!("the store has lost the file {hash}"))
    }

    /// Copies a file into the store.
    pub fn add_file(&self, source: &Path) -> Result<(FileHash, u64)> {
        let copy = NamedTempFile::new_in(&self.folder)?;
        // Some file systems copy without using more disk space, but only when
        // the copy is made in one go like this.
        fs::copy(source, copy.path())
            .with_context(|| format!("cannot read {}", source.display()))?;
        let (hash, size) = hash_of(copy.path())?;
        self.keep(copy, hash)?;
        Ok((hash, size))
    }

    /// Stores everything that can be read from `source`.
    pub fn add(&self, mut source: impl Read) -> Result<(FileHash, u64)> {
        let mut copy = NamedTempFile::new_in(&self.folder)?;
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; 256 * 1024];
        let mut size = 0;
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
            copy.write_all(&buffer[..count])?;
            size += count as u64;
        }
        self.keep(copy, FileHash(hasher.finalize()))?;
        Ok((FileHash(hasher.finalize()), size))
    }

    /// Stores a file that another node is sending, unless it is not the one
    /// it promised.
    pub async fn receive(
        &self,
        source: &mut (impl AsyncRead + Unpin),
        hash: FileHash,
        size: u64,
    ) -> Result<()> {
        let mut copy = NamedTempFile::new_in(&self.folder)?;
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; 256 * 1024];
        let mut missing = size;
        while missing > 0 {
            let most = buffer.len().min(missing as usize);
            let count = source.read(&mut buffer[..most]).await?;
            ensure!(count > 0, "the other node stopped in the middle of a file");
            hasher.update(&buffer[..count]);
            copy.write_all(&buffer[..count])?;
            missing -= count as u64;
        }
        let received = FileHash(hasher.finalize());
        ensure!(received == hash, "expected the file {hash} but received {received}");
        self.keep(copy, hash)
    }

    fn keep(&self, file: NamedTempFile, hash: FileHash) -> Result<()> {
        // Work units see these files directly, and nobody may change them.
        fs::set_permissions(file.path(), fs::Permissions::from_mode(0o444))?;
        file.persist(self.path(hash)).context("cannot add a file to the store")?;
        self.known.lock().unwrap().insert(hash);
        Ok(())
    }

    /// Builds a folder in which each file has its proper name. The files are
    /// hard links, so this takes no disk space.
    pub fn lay_out(&self, files: &[UnitFile], folder: &Path) -> Result<()> {
        for file in files {
            let place = folder.join(file.safe_path()?);
            if let Some(parent) = place.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::hard_link(self.path(file.hash), &place)
                .with_context(|| format!("cannot place the file {}", file.path))?;
        }
        Ok(())
    }

    /// Copies a file out of the store, replacing what was there in one go, so
    /// that an interruption cannot leave half a file. When this returns, the
    /// file is on the disk, and not even a power cut can undo it.
    pub fn copy_out(&self, file: &UnitFile, place: &Path) -> Result<()> {
        let folder = place.parent().context("a file needs a folder")?;
        fs::create_dir_all(folder)
            .with_context(|| format!("cannot create the folder {}", folder.display()))?;
        let copy = NamedTempFile::new_in(folder)?;
        fs::copy(self.path(file.hash), copy.path())
            .with_context(|| format!("cannot write {}", place.display()))?;
        fs::set_permissions(copy.path(), fs::Permissions::from_mode(0o644))?;
        copy.as_file().sync_all()?;
        copy.persist(place)?;
        // Some file systems cannot do this with a folder, and do not need it.
        let _ = File::open(folder)?.sync_all();
        Ok(())
    }

    /// Makes sure that these files are on the disk, so that not even a power cut can undo
    /// them.
    pub async fn put_on_disk(self: &Arc<Store>, files: Vec<FileHash>) -> Result<()> {
        let store = self.clone();
        let sync = move || {
            for hash in files {
                let sync = || File::open(store.path(hash))?.sync_all();
                sync().with_context(|| format!("cannot put the file {hash} on the disk"))?;
            }
            // Some file systems cannot do this with a folder, and do not need it.
            let _ = File::open(&store.folder)?.sync_all();
            Ok(())
        };
        spawn_blocking(sync).await?
    }

    /// Makes room for these files and protects them, whether they are already
    /// here or about to arrive.
    pub fn reserve(&self, files: &[UnitFile]) -> Result<Reservation> {
        let files: Vec<_> = files.iter().map(|file| (file.hash, file.size)).collect();
        // Others have to wait until this is over. If two units made room at the same
        // moment, each could delete what the other has just found here.
        let mut reserved = self.reserved.lock().unwrap();
        // This includes what other units are still waiting for.
        self.make_room(&reserved.keys().chain(&files).copied().collect())?;
        for file in &files {
            *reserved.entry(*file).or_default() += 1;
            self.mark_as_used(file.0);
        }
        Ok(Reservation { files, reserved: self.reserved.clone() })
    }

    /// Deletes the files that have not been used for longest, until there is room
    /// for those `in_use`.
    fn make_room(&self, in_use: &HashSet<(FileHash, u64)>) -> Result<()> {
        let size_in_use = in_use.iter().fold(0, |sum: u64, (_, size)| sum.saturating_add(*size));
        self.check_room_for(size_in_use)?;

        let unused = self.files_except(in_use)?;
        let limit = *self.limit.lock().unwrap();
        let mut total = size_in_use + unused.iter().map(|file| file.size).sum::<u64>();
        for file in unused {
            if total <= limit.0 {
                break;
            }
            fs::remove_file(file.path)?;
            total -= file.size;
        }
        Ok(())
    }

    /// Deletes the files that nobody has used for a week. Returns how many they
    /// were.
    fn delete_forgotten(&self) -> Result<u32> {
        // Nobody can begin to use one of them until this is over.
        let reserved = self.reserved.lock().unwrap();
        let mut deleted = 0;
        for file in self.files_except(&reserved.keys().copied().collect())? {
            // If someone has set the clock back, a file seems to come from the future.
            if file.last_use.elapsed().is_ok_and(|time| time > TIME_TO_FORGET) {
                fs::remove_file(file.path)?;
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Returns all files that are not `in_use`, in the order in which they can be
    /// deleted.
    fn files_except(&self, in_use: &HashSet<(FileHash, u64)>) -> Result<Vec<UnusedFile>> {
        let in_use: HashSet<_> = in_use.iter().map(|(hash, _)| *hash).collect();
        let mut unused = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            // Files still being written have other names: leave them alone.
            let Ok(hash) = entry.file_name().to_string_lossy().parse::<FileHash>() else {
                continue;
            };
            if !in_use.contains(&hash) {
                let details = entry.metadata()?;
                let (last_use, size) = (details.modified()?, details.len());
                unused.push(UnusedFile { last_use, size, path: entry.path() });
            }
        }
        unused.sort();
        Ok(unused)
    }

    fn mark_as_used(&self, hash: FileHash) {
        // If this fails, the file is deleted too early at worst, and has to come again.
        if let Ok(file) = File::open(self.path(hash)) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut reserved = self.reserved.lock().unwrap();
        for file in &self.files {
            if let Some(count) = reserved.get_mut(file) {
                *count -= 1;
                if *count == 0 {
                    reserved.remove(file);
                }
            }
        }
    }
}

impl fmt::Display for OverTheLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(
            formatter,
            "there would be {} MB of files in use, but this node keeps at most {}: its owner can \
             raise the limit with \"mulo share --cache\"",
            self.in_use >> 20,
            self.limit
        )
    }
}

impl Error for OverTheLimit {}

/// Reads all of a file. Returns the hash of its content, and its size.
pub fn hash_of(path: &Path) -> Result<(FileHash, u64)> {
    let mut hasher = blake3::Hasher::new();
    let size = io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok((FileHash(hasher.finalize()), size))
}

impl FileHash {
    /// The name of a file with this content.
    pub fn of(content: &[u8]) -> FileHash {
        FileHash(blake3::hash(content))
    }
}

impl FromStr for FileHash {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<FileHash> {
        let hash = blake3::Hash::from_hex(text).context("this is not the hash of a file")?;
        Ok(FileHash(hash))
    }
}

impl TryFrom<String> for FileHash {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<FileHash> {
        text.parse()
    }
}

impl From<FileHash> for String {
    fn from(hash: FileHash) -> String {
        hash.to_string()
    }
}

impl fmt::Display for FileHash {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "{}", self.0.to_hex())
    }
}

impl fmt::Debug for FileHash {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    fn store_of(limit: u64) -> (tempfile::TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("files"), Size(limit)).unwrap();
        (folder, store)
    }

    /// A file with this content, which no store has yet.
    fn file(content: &str) -> UnitFile {
        let hash = FileHash::of(content.as_bytes());
        UnitFile { path: format!("in/{content}"), hash, size: content.len() as u64 }
    }

    fn add(store: &Store, content: &str) -> UnitFile {
        let file = file(content);
        assert_eq!(store.add(content.as_bytes()).unwrap(), (file.hash, file.size));
        file
    }

    fn pretend_last_use(store: &Store, file: &UnitFile, time: SystemTime) {
        File::open(store.path(file.hash)).unwrap().set_modified(time).unwrap();
    }

    #[test]
    fn the_same_content_is_stored_once() {
        let (_folder, store) = store_of(1000);
        assert_eq!(add(&store, "weights").hash, add(&store, "weights").hash);
        assert_eq!(fs::read_dir(&store.folder).unwrap().count(), 1);
    }

    #[test]
    fn files_that_a_crash_left_half_written_are_deleted() {
        let (_folder, store) = store_of(1000);
        let whole = add(&store, "whole");
        let (_, half) = NamedTempFile::new_in(&store.folder).unwrap().keep().unwrap();
        let store = Store::open(store.folder, Size(1000)).unwrap();
        assert!(store.has(&whole) && !half.exists());
    }

    #[test]
    fn a_folder_is_laid_out_with_the_original_names() {
        let (folder, store) = store_of(1000);
        let mut file = add(&store, "hello");
        file.path = "job/scripts/train.py".into();
        store.lay_out(&[file], folder.path()).unwrap();
        let content = fs::read(folder.path().join("job/scripts/train.py")).unwrap();
        assert_eq!(content, b"hello");
    }

    #[test]
    fn a_file_cannot_be_placed_outside_its_folder() {
        let (folder, store) = store_of(1000);
        for path in ["../escape", "/etc/escape", "in/../../escape", ""] {
            let mut file = add(&store, "hello");
            file.path = path.into();
            assert!(store.lay_out(&[file], folder.path()).is_err(), "{path}");
        }
    }

    #[tokio::test]
    async fn an_altered_file_is_refused() {
        let (_folder, store) = store_of(1000);
        let promised = file("good");
        assert!(store.receive(&mut &b"evil"[..], promised.hash, 4).await.is_err());
        assert!(store.receive(&mut &b"go"[..], promised.hash, 4).await.is_err());
        assert!(!store.has(&promised));
        store.receive(&mut &b"good"[..], promised.hash, 4).await.unwrap();
        assert!(store.has(&promised));
    }

    #[test]
    fn a_file_that_a_power_cut_left_too_short_is_missing_until_it_arrives_again() {
        let (_folder, store) = store_of(1000);
        let weights = add(&store, "weights");
        fs::remove_file(store.path(weights.hash)).unwrap();
        fs::write(store.path(weights.hash), "").unwrap();
        assert!(!store.has(&weights));
        add(&store, "weights");
        assert!(store.has(&weights));
    }

    /// Puts something else in a file, as long as it was before.
    fn damage(store: &Store, file: &UnitFile) {
        fs::remove_file(store.path(file.hash)).unwrap();
        fs::write(store.path(file.hash), vec![b'?'; file.size as usize]).unwrap();
    }

    #[test]
    fn a_file_that_the_disk_has_damaged_is_missing_until_it_arrives_again() {
        let (_folder, store) = store_of(1000);
        let (weights, picture) = (add(&store, "weights"), add(&store, "picture"));
        damage(&store, &weights);
        let store = Store::open(store.folder, Size(1000)).unwrap();
        assert!(!store.has(&weights) && store.has(&picture));
        add(&store, "weights");
        assert!(store.has(&weights));
    }

    /// Every unit asks for all its files, and they may take many GB.
    #[test]
    fn a_file_is_not_read_again_and_again() {
        let (_folder, store) = store_of(1000);
        let weights = add(&store, "weights");
        let is_read_now = |store: &Store| {
            damage(store, &weights);
            !store.has(&weights)
        };
        assert!(!is_read_now(&store), "it has just arrived");
        add(&store, "weights");
        let store = Store::open(store.folder, Size(1000)).unwrap();
        assert!(store.has(&weights));
        assert!(!is_read_now(&store), "it was read a moment ago");
    }

    #[tokio::test]
    async fn files_with_the_same_content_are_missing_only_once() {
        let (_folder, store) = store_of(1000);
        let (here, one) = (add(&store, "here"), file("missing"));
        let other = UnitFile { path: "in/copy".into(), ..one.clone() };
        let missing = Arc::new(store).find_missing(&[here, one.clone(), other]).await.unwrap();
        assert!(missing == [one]);
    }

    #[test]
    fn a_request_that_can_never_fit_is_refused_without_deleting_anything() {
        let (_folder, store) = store_of(100);
        let useful = add(&store, "useful");
        let huge = |name: &str, size| UnitFile { size, ..file(name) };
        for files in [
            vec![huge("a", 101)],
            // Without care, their sum would be 1.
            vec![huge("a", u64::MAX), huge("b", 2)],
            // The same file, with two sizes.
            vec![huge("a", 101), huge("a", 1)],
            vec![huge("a", 1), huge("a", 101)],
        ] {
            assert!(store.reserve(&files).is_err());
            assert!(store.has(&useful));
        }
    }

    #[test]
    fn files_in_use_are_never_deleted_to_make_room() {
        let (_folder, store) = store_of(10);
        let in_use = add(&store, "12345");
        let old = add(&store, "abcde");
        let reservation = store.reserve(std::slice::from_ref(&in_use)).unwrap();

        let _arriving = store.reserve(&[file("a new")]).unwrap();
        assert!(store.has(&in_use) && !store.has(&old));

        let too_much = file("other");
        assert!(store.reserve(std::slice::from_ref(&too_much)).is_err());
        drop(reservation);
        assert!(store.reserve(&[too_much]).is_ok());
    }

    #[test]
    fn the_files_used_least_recently_make_room_for_others() {
        let (_folder, store) = store_of(15);
        let files = ["12345", "67890", "abcde"].map(|content| add(&store, content));
        for (file, days) in files.iter().zip([2, 3, 1]) {
            pretend_last_use(&store, file, SystemTime::now() - days * DAY);
        }
        let _arriving = store.reserve(&[file("a new")]).unwrap();
        assert_eq!(files.map(|file| store.has(&file)), [true, false, true]);
    }

    #[tokio::test(start_paused = true)]
    async fn files_that_nobody_has_used_for_a_week_are_deleted() {
        let (_folder, store) = store_of(1000);
        let names = ["old", "recent", "in use", "used again", "from the future"];
        let files = names.map(|name| add(&store, name));
        let [old, recent, in_use, used_again, from_the_future] = &files;
        let _kept = store.reserve(std::slice::from_ref(in_use)).unwrap();
        for file in [old, in_use, used_again] {
            pretend_last_use(&store, file, SystemTime::now() - 8 * DAY);
        }
        pretend_last_use(&store, recent, SystemTime::now() - 6 * DAY);
        pretend_last_use(&store, from_the_future, SystemTime::now() + 8 * DAY);

        let run_for = |seconds| timeout(Duration::from_secs(seconds), watch(&store));
        run_for(60).await.unwrap_err();
        assert!(store.has(old), "a job that goes on may still ask for it");
        drop(store.reserve(std::slice::from_ref(used_again)).unwrap());
        run_for(3600).await.unwrap_err();
        assert_eq!(files.each_ref().map(|file| store.has(file)), [false, true, true, true, true]);
    }

    /// All of them have to delete older files, and none may fail because another
    /// was faster, or lose what it has just found here.
    #[test]
    fn units_that_start_at_the_same_moment_do_not_get_in_each_other_s_way() {
        let (_folder, store) = store_of(70);
        let unit = |number: usize| {
            for turn in 0..500 {
                let file = add(&store, &format!("file {}", (7 * number + 3 * turn) % 20));
                let _kept = store.reserve(std::slice::from_ref(&file)).unwrap();
                let is_here = store.has(&file);
                std::thread::yield_now();
                assert!(!is_here || store.has(&file), "someone has deleted it");
            }
        };
        std::thread::scope(|scope| {
            for number in 0..8 {
                scope.spawn(move || unit(number));
            }
        });
    }

    #[test]
    fn files_that_are_still_on_their_way_take_room_too() {
        let (_folder, store) = store_of(10);
        let (one, other) = (file("12345"), file("abcde"));
        let _first = store.reserve(std::slice::from_ref(&one)).unwrap();
        let second = store.reserve(&[one, other]).unwrap();
        let too_much = file("a more");
        let error = store.reserve(std::slice::from_ref(&too_much)).err().unwrap();
        assert!(error.is::<OverTheLimit>(), "{error}");
        drop(second);
        assert!(store.reserve(&[file("a new")]).is_ok());
    }
}
