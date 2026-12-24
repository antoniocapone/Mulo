//! Decides which files a work unit may hand back.
//!
//! Results come from other people's programs, so only plain data gets through:
//! no links, no paths that lead elsewhere, no formats that can carry code.

use std::fs::File;
use std::io::Read;

use anyhow::{Context, Result, ensure};
use tar::{Archive, EntryType};

use crate::job::UnitFile;
use crate::quantity::Size;
use crate::store::Store;

const SAFE_FORMATS: [&str; 5] = ["safetensors", "json", "csv", "npy", "png"];
const MOST_FILES: usize = 10_000;
/// Far more than the description at the start of an npy file ever takes.
const LONGEST_DESCRIPTION: u64 = 1 << 16;

/// Checks a list of results, as announced by the worker that produced them.
pub fn check(files: &[UnitFile], limit: Size) -> Result<()> {
    ensure!(files.len() <= MOST_FILES, "the unit wrote more than {MOST_FILES} files");
    for file in files {
        check_name(file)?;
    }
    let total: u128 = files.iter().map(|file| u128::from(file.size)).sum();
    ensure!(total <= u128::from(limit.0), "the results take more than {limit}");
    Ok(())
}

/// Stores the files of a unit's `/out` folder, received as a tar archive.
pub fn unpack(archive: impl Read, store: &Store, limit: Size) -> Result<Vec<UnitFile>> {
    let mut files = Vec::new();
    let mut total = 0;
    for entry in Archive::new(archive).entries()? {
        let entry = entry.context("cannot read what the unit wrote")?;
        let full_path = entry.path()?.into_owned();
        let path =
            full_path.strip_prefix("out")?.to_str().context("a result has a garbled name")?;
        match entry.header().entry_type() {
            EntryType::Directory => continue,
            EntryType::Regular => {}
            _ => anyhow::bail!("\"{path}\" is not a plain file: links and devices are refused"),
        }

        // Check before copying, so that a huge file never reaches the disk.
        total += entry.size();
        ensure!(total <= limit.0, "the results take more than {limit}");
        let path = path.to_owned();
        let (hash, size) = store.add(entry)?;
        files.push(UnitFile { path, hash, size });
        check(&files, limit)?;
    }
    refuse_hidden_code(&files, store)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Refuses npy files that hold Python objects. These are stored with pickle,
/// and can run code on the machine that opens them.
pub fn refuse_hidden_code(files: &[UnitFile], store: &Store) -> Result<()> {
    for file in files.iter().filter(|file| file.path.ends_with(".npy")) {
        let mut start = Vec::new();
        File::open(store.path(file.hash))?.take(LONGEST_DESCRIPTION).read_to_end(&mut start)?;
        let (description, _) = split_npy(&start)
            .with_context(|| format!("\"{}\" is not a valid npy file", file.path))?;
        // The type of an object is written "O" or "object", and a backslash
        // could hide either.
        let is_plain = !description.contains(['O', '\\']) && !description.contains("object");
        ensure!(is_plain, "\"{}\" holds Python objects: only save numbers", file.path);
    }
    Ok(())
}

/// Splits an npy file into its description, such as
/// `{'descr': '<f4', 'shape': (3, 2), …}`, and the numbers that follow.
pub fn split_npy(file: &[u8]) -> Option<(&str, &[u8])> {
    let (start, length) = match file.strip_prefix(b"\x93NUMPY")?.first()? {
        1 => (10, usize::from(u16::from_le_bytes(*file.get(8..10)?.as_array()?))),
        _ => (12, u32::from_le_bytes(*file.get(8..12)?.as_array()?) as usize),
    };
    let (description, numbers) = file.get(start..)?.split_at_checked(length)?;
    Some((std::str::from_utf8(description).ok()?, numbers))
}

fn check_name(file: &UnitFile) -> Result<()> {
    let extension = file.safe_path()?.extension().unwrap_or_default();
    ensure!(
        SAFE_FORMATS.iter().any(|format| extension == *format),
        "\"{}\" is refused: results must be {}",
        file.path,
        SAFE_FORMATS.join(", ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unpack_one(kind: EntryType, name: &str, content: &[u8]) -> Result<Vec<UnitFile>> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(content.len() as u64);
        if kind == EntryType::Symlink {
            header.set_link_name("/etc/passwd")?;
        }
        // The library refuses to write dangerous names, but an attacker would not.
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        let mut archive = tar::Builder::new(Vec::new());
        archive.append(&header, content)?;

        let folder = tempfile::tempdir()?;
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1))?;
        unpack(&archive.into_inner()?[..], &store, Size(10))
    }

    #[test]
    fn plain_data_is_accepted() {
        let files = unpack_one(EntryType::Regular, "out/deep/metrics.json", b"{}").unwrap();
        assert_eq!((files[0].path.as_str(), files[0].size), ("deep/metrics.json", 2));
    }

    #[test]
    fn formats_that_can_carry_code_are_refused() {
        for name in ["out/model.pt", "out/model.pkl", "out/run.sh", "out/json"] {
            assert!(unpack_one(EntryType::Regular, name, b"x").is_err(), "{name}");
        }
    }

    #[test]
    fn links_and_paths_that_lead_elsewhere_are_refused() {
        assert!(unpack_one(EntryType::Symlink, "out/a.json", b"").is_err());
        assert!(unpack_one(EntryType::Link, "out/a.json", b"").is_err());
        assert!(unpack_one(EntryType::Regular, "out/../../a.json", b"x").is_err());
        assert!(unpack_one(EntryType::Regular, "/etc/a.json", b"x").is_err());
    }

    #[test]
    fn results_larger_than_the_limit_are_refused() {
        assert!(unpack_one(EntryType::Regular, "out/a.npy", &[0; 11]).is_err());
    }

    #[test]
    fn arrays_that_hide_code_are_refused() {
        let store_npy = |description: &str| {
            let length = (description.len() as u16).to_le_bytes();
            let file = [b"\x93NUMPY\x01\x00", &length[..], description.as_bytes()].concat();
            let folder = tempfile::tempdir().unwrap();
            let store = Store::open(folder.path().into(), Size::gigabytes(1)).unwrap();
            let (hash, size) = store.add(&file[..]).unwrap();
            refuse_hidden_code(&[UnitFile { path: "a.npy".into(), hash, size }], &store)
        };
        assert!(store_npy("{'descr': '<f4', 'fortran_order': False, 'shape': (3,), }").is_ok());
        for objects in ["{'descr': '|O'}", "{'descr': 'object'}", r"{'descr': '\x4f'}"] {
            assert!(store_npy(objects).is_err(), "{objects}");
        }
    }
}
