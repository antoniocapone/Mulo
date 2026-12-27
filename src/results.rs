//! Decides which files a work unit may hand back.
//!
//! Results come from other people's programs, so only plain data gets through:
//! no links, no paths that lead elsewhere, no formats that can carry code.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::job::{UnitFile, total_size};
use crate::quantity::Size;
use crate::store::Store;

const SAFE_FORMATS: [&str; 5] = ["safetensors", "json", "csv", "npy", "png"];
pub const MOST_FILES: usize = 10_000;
/// The longest name, in bytes, that a disk accepts for a file or a folder.
const LONGEST_NAME: usize = 255;
/// A whole path may be longer, but the folder of the results comes before it.
const LONGEST_PATH: usize = 1000;
/// Far more than the description at the start of an npy file ever takes.
const LONGEST_DESCRIPTION: u64 = 1 << 16;

/// Checks a list of results, as announced by the worker that produced them.
pub fn check(files: &[UnitFile], limit: Size) -> Result<()> {
    ensure!(files.len() <= MOST_FILES, "the unit wrote more than {MOST_FILES} files");
    for file in files {
        check_name(file)?;
    }
    check_places(files)?;
    ensure!(total_size(files) <= limit.0, "the results take more than {limit}");
    Ok(())
}

/// Refuses npy files that may hold Python objects. These are stored with
/// pickle, and can run code on the machine that opens them.
pub fn refuse_hidden_code(files: &[UnitFile], store: &Store) -> Result<()> {
    for file in files.iter().filter(|file| file.path.ends_with(".npy")) {
        let mut start = Vec::new();
        File::open(store.path(file.hash))?.take(LONGEST_DESCRIPTION).read_to_end(&mut start)?;
        let (description, _) = split_npy(&start)
            .with_context(|| format!("{:?} is not a valid npy file", file.path))?;
        ensure!(
            describes_plain_data(description),
            "{:?} is refused: an npy file may only hold numbers or text, not Python objects",
            file.path
        );
    }
    Ok(())
}

/// Whether an npy file holds numbers or text, by its description. It must be
/// word for word as numpy writes it. Python understands many more ways to say
/// the same, such as `'ob' 'ject'` for an object, and one of them would escape us.
fn describes_plain_data(description: &str) -> bool {
    let split = || {
        let (kind, rest) = description.strip_prefix("{'descr': '")?.split_once("', ")?;
        let (order, rest) = rest.strip_prefix("'fortran_order': ")?.split_once(", ")?;
        let (shape, end) = rest.strip_prefix("'shape': (")?.split_once("), }")?;
        Some((kind, order, shape, end))
    };
    split().is_some_and(|(kind, order, shape, end)| {
        is_number_or_text(kind)
            && ["True", "False"].contains(&order)
            && shape.chars().all(|letter| letter.is_ascii_digit() || ", ".contains(letter))
            && end.trim().is_empty()
    })
}

/// Whether numpy uses this name, such as `<f4`, for a kind of number, date or
/// text. A date also has a unit, as in `<M8[ns]`.
fn is_number_or_text(kind: &str) -> bool {
    let Some(size) = kind
        .trim_start_matches(['<', '>', '|', '='])
        .strip_prefix(['b', 'i', 'u', 'f', 'c', 'm', 'M', 'S', 'U', 'V'])
    else {
        return false;
    };
    let (size, unit) = size.split_once('[').unwrap_or((size, "]"));
    let is_unit = |unit: &str| unit.chars().all(|letter| letter.is_ascii_alphanumeric());
    size.chars().all(|letter| letter.is_ascii_digit())
        && unit.strip_suffix(']').is_some_and(is_unit)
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
    let is_short = |name: &OsStr| name.len() <= LONGEST_NAME;
    ensure!(
        file.path.len() <= LONGEST_PATH && Path::new(&file.path).iter().all(is_short),
        "the name of a result is too long: \"{}…\"",
        file.path.chars().take(50).collect::<String>()
    );
    let path = file.safe_path()?;
    ensure!(
        !file.path.contains(char::is_control),
        "{path:?} is refused: there is a special character in its name"
    );
    let extension = path.extension().unwrap_or_default();
    ensure!(
        SAFE_FORMATS.iter().any(|format| extension == *format),
        "{path:?} is refused: results must be {}",
        SAFE_FORMATS.join(", ")
    );
    Ok(())
}

/// No program can write two files in the same place, or one inside another. A
/// worker that says so is making it up, and we could not save them.
fn check_places(files: &[UnitFile]) -> Result<()> {
    let places: BTreeSet<&Path> = files.iter().map(|file| Path::new(&file.path)).collect();
    ensure!(places.len() == files.len(), "two of the results have the same name");
    for place in &places {
        let is_in_a_file = place.ancestors().skip(1).any(|folder| places.contains(folder));
        ensure!(!is_in_a_file, "{place:?} cannot be inside another file");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks a result with this name and size, when at most 10 bytes are fine.
    fn check_one(path: &str, size: u64) -> Result<()> {
        let hash = "0".repeat(64).parse()?;
        check(&[UnitFile { path: path.into(), hash, size }], Size(10))
    }

    #[test]
    fn plain_data_is_accepted() {
        assert!(check_one("deep/metrics.json", 10).is_ok());
    }

    #[test]
    fn formats_that_can_carry_code_are_refused() {
        for name in ["model.pt", "model.pkl", "run.sh", "json"] {
            assert!(check_one(name, 1).is_err(), "{name}");
        }
    }

    #[test]
    fn paths_that_lead_elsewhere_are_refused() {
        for name in ["../../a.json", "/etc/a.json", "a.json/", "deep//a.json", "./a.json"] {
            assert!(check_one(name, 1).is_err(), "{name}");
        }
        let error = check_one("../\x1b[2J\n.json", 1).unwrap_err().to_string();
        assert!(!error.contains(char::is_control), "it reaches the terminal: {error:?}");
    }

    #[test]
    fn names_that_the_disk_would_not_accept_are_refused() {
        let long = |length| format!("{}.json", "x".repeat(length - ".json".len()));
        assert!(check_one(&long(LONGEST_NAME), 1).is_ok());
        assert!(check_one(&long(LONGEST_NAME + 1), 1).is_err());
        assert!(check_one(&format!("{}/a.json", long(LONGEST_NAME + 1)), 1).is_err());
        assert!(check_one(&format!("{}a.json", "x/".repeat(LONGEST_PATH / 2)), 1).is_err());
        for name in ["\0a.json", "a\0.json", "a\n.json", "\x1b[2Ja.json"] {
            assert!(check_one(name, 1).is_err(), "{name:?}");
        }
    }

    #[test]
    fn results_that_cannot_all_be_there_are_refused() {
        let check_all = |names: &[&str]| {
            let hash = "0".repeat(64).parse().unwrap();
            let file = |name: &&str| UnitFile { path: name.to_string(), hash, size: 0 };
            check(&names.iter().map(file).collect::<Vec<_>>(), Size(10))
        };
        assert!(check_all(&["a.json", "b.json", "deep/a.json"]).is_ok());
        assert!(check_all(&["a.json", "b.json", "a.json"]).is_err());
        assert!(check_all(&["a.json", "a.json/deep/b.json"]).is_err());
    }

    #[test]
    fn results_larger_than_the_limit_are_refused() {
        assert!(check_one("a.npy", 11).is_err());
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
        let describe = |kind: &str| {
            format!("{{'descr': {kind}, 'fortran_order': False, 'shape': (3, 2), }}      \n")
        };
        for kind in ["'<f4'", "'|b1'", "'>c16'", "'<U12'", "'<M8[ns]'", "'<m8[25s]'"] {
            store_npy(&describe(kind)).expect(kind);
        }
        // All of these are objects for numpy, or could be.
        for kind in [
            "'|O'",
            "'object'",
            r"'\x4f'",
            "'ob' 'ject'",
            "'ob' # nothing\n'ject'",
            "'|T16'",
            "[('a', '|O')]",
            "'<f4,O'",
        ] {
            assert!(store_npy(&describe(kind)).is_err(), "{kind}");
        }
        // Python believes the last of two answers.
        let twice = "{'descr': '<f4', 'fortran_order': False, 'shape': (3,), 'descr': 'object', }";
        assert!(store_npy(twice).is_err());
    }
}
