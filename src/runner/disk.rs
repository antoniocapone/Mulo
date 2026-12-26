//! Keeps a part of the disk free for the owner of this machine.
//!
//! Docker tells how much a unit has written, but only now and then, and without
//! counting its files: a few million of them can fill a disk even if they are
//! empty. So everything that runs here also stops as soon as the disk is almost
//! full, whoever has filled it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rustix::fs::{StatVfs, statvfs};

const LEAST_SPACE: u64 = 2 << 30;
/// Many disks can hold only so many files, however small.
const LEAST_FILES: u64 = 100_000;
/// A fast disk takes some gigabytes in a second.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_millis(200);

pub struct Disk {
    /// Any folder on it.
    folder: PathBuf,
}

impl Disk {
    /// The disk where Docker keeps what containers write. Docker may live in a
    /// machine of its own, where we cannot look. Then what counts is the disk of
    /// the node, because the results arrive there.
    pub fn new(docker: Option<String>, node: &Path) -> Disk {
        let docker = docker.map(PathBuf::from).filter(|folder| statvfs(folder).is_ok());
        Disk { folder: docker.unwrap_or_else(|| node.to_owned()) }
    }

    pub async fn wait_until_almost_full(&self) -> Result<()> {
        loop {
            let disk = statvfs(&self.folder).context("cannot tell how full the disk is")?;
            if is_almost_full(&disk) {
                return Ok(());
            }
            tokio::time::sleep(TIME_BETWEEN_LOOKS).await;
        }
    }
}

fn is_almost_full(disk: &StatVfs) -> bool {
    // Some disks have no limit on the number of files, and say so with a zero.
    let counts_files = disk.f_files > 0;
    disk.f_bavail.saturating_mul(disk.f_frsize) < LEAST_SPACE
        || counts_files && disk.f_favail < LEAST_FILES
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disk with this many blocks of 4 KB left, and room for so many files.
    fn disk(blocks_left: u64, files: u64, files_left: u64) -> StatVfs {
        let real = statvfs("/").unwrap();
        let (f_files, f_favail) = (files, files_left);
        StatVfs { f_frsize: 4096, f_bavail: blocks_left, f_files, f_favail, ..real }
    }

    #[test]
    fn a_disk_is_almost_full_if_it_lacks_room_for_bytes_or_for_files() {
        let (gigabyte, many) = (1 << 18, 30_000_000);
        assert!(!is_almost_full(&disk(3 * gigabyte, many, many / 2)));
        assert!(is_almost_full(&disk(gigabyte, many, many / 2)));
        assert!(is_almost_full(&disk(3 * gigabyte, many, 50_000)));
        // As btrfs says.
        assert!(!is_almost_full(&disk(3 * gigabyte, 0, 0)));
    }

    #[test]
    fn a_docker_that_is_elsewhere_leaves_the_disk_of_the_node() {
        let folder = |docker: &str| Disk::new(Some(docker.into()), Path::new("/node")).folder;
        assert_eq!(folder("/"), Path::new("/"));
        assert_eq!(folder("/inside/another/machine"), Path::new("/node"));
    }
}
