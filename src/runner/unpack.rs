//! Stores what a container has written to `/out`.
//!
//! Docker hands it over as a tar archive. It comes from someone else's program,
//! so only plain files get through: no links, and no paths that lead elsewhere.

use std::io::Read;

use anyhow::{Context, Result, bail, ensure};
use tar::{Archive, EntryType};

use crate::job::UnitFile;
use crate::quantity::Size;
use crate::store::Store;

pub fn unpack(
    archive: impl Read,
    store: &Store,
    limit: Size,
    most_files: usize,
) -> Result<Vec<UnitFile>> {
    let mut files = Vec::new();
    let mut total = 0;
    for entry in Archive::new(archive).entries()? {
        let entry = entry.context("cannot read what the program wrote")?;
        let full_path = entry.path()?.into_owned();
        let path = full_path.strip_prefix("out")?.to_str().context("a file has a garbled name")?;
        match entry.header().entry_type() {
            EntryType::Directory => continue,
            EntryType::Regular => {}
            _ => bail!("\"{path}\" is not a plain file: links and devices are refused"),
        }

        // Check before copying, so that a huge file never reaches the disk.
        total += entry.size();
        ensure!(total <= limit.0, "the program wrote more than {limit}");
        ensure!(files.len() < most_files, "the program wrote more than {most_files} files");
        let path = path.to_owned();
        let (hash, size) = store.add(entry)?;
        let file = UnitFile { path, hash, size };
        file.safe_path()?;
        files.push(file);
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unpacks files with this name and content, up to 10 bytes and 2 files.
    fn unpack_some(kind: EntryType, names: &[&str], content: &[u8]) -> Result<Vec<UnitFile>> {
        let mut archive = tar::Builder::new(Vec::new());
        for name in names {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(content.len() as u64);
            if kind == EntryType::Symlink {
                header.set_link_name("/etc/passwd")?;
            }
            // The library refuses to write dangerous names, but an attacker would not.
            header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            archive.append(&header, content)?;
        }
        let folder = tempfile::tempdir()?;
        let store = Store::open(folder.path().join("files"), Size::gigabytes(1))?;
        unpack(&archive.into_inner()?[..], &store, Size(10), 2)
    }

    #[test]
    fn plain_files_are_stored_with_their_path_inside_the_folder() {
        let names = ["out/deep/metrics.json", "out/a.csv"];
        let files = unpack_some(EntryType::Regular, &names, b"{}").unwrap();
        let found: Vec<_> = files.iter().map(|file| (file.path.as_str(), file.size)).collect();
        assert_eq!(found, [("a.csv", 2), ("deep/metrics.json", 2)]);
    }

    #[test]
    fn links_and_paths_that_lead_elsewhere_are_refused() {
        assert!(unpack_some(EntryType::Symlink, &["out/a.json"], b"").is_err());
        assert!(unpack_some(EntryType::Link, &["out/a.json"], b"").is_err());
        assert!(unpack_some(EntryType::Regular, &["out/../../a.json"], b"x").is_err());
        assert!(unpack_some(EntryType::Regular, &["/etc/a.json"], b"x").is_err());
    }

    #[test]
    fn a_program_cannot_write_more_than_it_may() {
        assert!(unpack_some(EntryType::Regular, &["out/a"], &[0; 10]).is_ok());
        assert!(unpack_some(EntryType::Regular, &["out/a"], &[0; 11]).is_err());
        assert!(unpack_some(EntryType::Regular, &["out/a", "out/b"], &[0; 6]).is_err());
        assert!(unpack_some(EntryType::Regular, &["out/a", "out/b", "out/c"], b"").is_err());
    }
}
