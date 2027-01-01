//! The libraries that a job brings along, besides those in its image.
//!
//! The manifest names them, and the node that sends the job gets them from
//! PyPI, as `runner/pip.rs` explains. From there on they are files of the job,
//! like its scripts. The owner of every other machine decides which of them may
//! come there.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::job::UnitFile;

/// Where a unit finds them. In there, they are in a folder with the name of the
/// Python that they were made for.
pub const FOLDER: &str = "libraries/";

/// The name of a library on PyPI. `Foo_Bar` and `foo-bar` are the same there,
/// so here it is always written in the second way.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LibraryName(String);

/// What a job says about its libraries before it brings them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Libraries {
    /// Those in its manifest. They may bring others that they need.
    pub names: BTreeSet<LibraryName>,
    /// The only Python that can use them, such as `cpython-313-x86_64-linux-gnu`.
    pub python: String,
}

impl Libraries {
    /// Finds the libraries among the files of a job that has asked for these.
    /// There are none if its image has them all.
    pub fn among(files: &[UnitFile], wanted: &[String]) -> Result<Option<Libraries>> {
        let mut paths = files.iter().filter_map(|file| file.path.strip_prefix(FOLDER));
        let Some((python, _)) = paths.find_map(|path| path.split_once('/')) else {
            return Ok(None);
        };
        let names = wanted.iter().map(|library| name_in(library)).collect::<Result<_>>()?;
        Ok(Some(Libraries { names, python: python.to_owned() }))
    }

    /// Fails if they are of no use in an image with this Python.
    pub fn check_python(&self, python: Option<&str>) -> Result<()> {
        ensure!(
            python == Some(&self.python),
            "the libraries of this job are for {}, but its image has {}: run \"mulo prepare\" \
             on both machines",
            self.python,
            python.unwrap_or("no Python")
        );
        Ok(())
    }
}

/// The name in what a manifest asks for, which may also say which versions are
/// good, as in `timm==1.0.32`.
pub fn name_in(library: &str) -> Result<LibraryName> {
    let end = library.find(|letter| !is_in_names(letter)).unwrap_or(library.len());
    let (name, versions) = library.split_at(end);
    // Addresses and files are refused: other machines trust only what is on PyPI.
    let is_in_versions = |letter| is_in_names(letter) || "[]<>=!~,*+ ".contains(letter);
    ensure!(
        is_name(name) && versions.chars().all(is_in_versions),
        "\"{library}\" is not a library: write its name on PyPI and, if it matters, its version, \
         such as \"timm\" or \"timm==1.0.32\""
    );
    name.parse()
}

/// Fails if this does not name a library and one version of it, such as
/// `timm==1.0.32`.
pub fn check_version(library: &str) -> Result<()> {
    let is_in_version = |letter| is_in_names(letter) || "+!".contains(letter);
    let is_exact = library.split_once("==").is_some_and(|(name, version)| {
        is_name(name) && !version.is_empty() && version.chars().all(is_in_version)
    });
    ensure!(is_exact, "\"{library}\" is not an exact version: write it like \"timm==1.0.32\"");
    Ok(())
}

/// Whether there is any library among the files of a unit.
pub fn are_among(files: &[UnitFile]) -> bool {
    files.iter().any(is_library)
}

pub fn is_library(file: &UnitFile) -> bool {
    file.path.starts_with(FOLDER)
}

/// The libraries among the files of a job, each with its exact version, such as
/// `timm==1.0.32`. All of them have a folder like `timm-1.0.32.dist-info`.
pub fn versions(files: &[UnitFile]) -> Vec<String> {
    let paths = files.iter().filter_map(|file| file.path.strip_prefix(FOLDER));
    let folders = paths.filter_map(|path| path.split_once(".dist-info/"));
    let names = folders.filter_map(|(folder, _)| folder.rsplit('/').next());
    let versions: BTreeSet<String> = names.map(|name| name.replacen('-', "==", 1)).collect();
    versions.into_iter().collect()
}

fn is_in_names(letter: char) -> bool {
    letter.is_ascii_alphanumeric() || "-_.".contains(letter)
}

fn is_name(text: &str) -> bool {
    text.starts_with(|letter: char| letter.is_ascii_alphanumeric()) && text.chars().all(is_in_names)
}

impl FromStr for LibraryName {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<LibraryName> {
        ensure!(
            is_name(text),
            "\"{text}\" is not the name of a library: write it as on PyPI and without a version, \
             such as timm"
        );
        let parts = text.split(['-', '_', '.']).filter(|part| !part.is_empty());
        Ok(LibraryName(parts.collect::<Vec<_>>().join("-").to_lowercase()))
    }
}

impl TryFrom<String> for LibraryName {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<LibraryName> {
        text.parse()
    }
}

impl From<LibraryName> for String {
    fn from(name: LibraryName) -> String {
        name.0
    }
}

impl fmt::Display for LibraryName {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::FileHash;

    const PYTHON: &str = "libraries/cpython-313-x86_64-linux-gnu";

    fn files(paths: &[&str]) -> Vec<UnitFile> {
        let hash: FileHash = "0".repeat(64).parse().unwrap();
        paths.iter().map(|path| UnitFile { path: path.to_string(), hash, size: 5 }).collect()
    }

    #[test]
    fn a_library_is_recognised_however_it_is_written() {
        for library in [
            "huggingface-hub",
            "Huggingface_Hub",
            "huggingface.hub==2.8",
            "huggingface__hub[cli]>=2, <3",
        ] {
            assert_eq!(name_in(library).unwrap().to_string(), "huggingface-hub", "{library}");
        }
    }

    #[test]
    fn a_job_can_only_ask_for_what_is_on_pypi() {
        for trick in [
            "",
            "--index-url=http://evil",
            "-rlist.txt",
            "timm @ http://evil/timm.whl",
            "http://evil/timm.whl",
            "../timm.whl",
            "./timm",
            "timm; rm",
            "timm\n--pre",
            " timm",
        ] {
            assert!(name_in(trick).is_err(), "{trick}");
        }
    }

    #[test]
    fn a_version_is_exact_or_it_is_refused() {
        for right in ["timm==1.0.32", "huggingface_hub==2.8.0rc1", "torch==2.16.0+cpu"] {
            assert!(check_version(right).is_ok(), "{right}");
        }
        for wrong in [
            "",
            "timm",
            "timm>=1",
            "timm==",
            "timm==1.*",
            "timm==1 --pre",
            "timm==1\n--index-url=evil",
            "--pre==1",
            "timm==http://evil",
        ] {
            assert!(check_version(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn an_owner_allows_a_library_whatever_its_version() {
        assert!("timm".parse::<LibraryName>().is_ok());
        let error = "timm==1.0.32".parse::<LibraryName>().unwrap_err().to_string();
        assert!(error.contains("without a version"), "{error}");
    }

    #[test]
    fn the_files_of_a_job_say_what_it_brings() {
        let timm = format!("{PYTHON}/lib/python3.13/site-packages/timm-1.0.32.dist-info/METADATA");
        let hub = timm.replace("timm-1.0.32", "huggingface_hub-2.8.0");
        let data = "in/data/a-1.dist-info/a.npy";
        let files = files(&["job/train.py", &timm, &hub, data]);
        let brought = versions(&files);
        assert_eq!(brought, ["huggingface_hub==2.8.0", "timm==1.0.32"]);
        brought.iter().for_each(|library| check_version(library).unwrap());

        let libraries = Libraries::among(&files, &["Timm>=1".into()]).unwrap().unwrap();
        assert_eq!(libraries.names, ["timm".parse().unwrap()].into());
        assert_eq!(libraries.python, "cpython-313-x86_64-linux-gnu");
    }

    #[test]
    fn a_job_brings_nothing_when_its_image_has_all_that_it_wants() {
        let files = files(&["job/train.py", "in/libraries/data/a.csv"]);
        assert_eq!(Libraries::among(&files, &["numpy".into()]).unwrap(), None);
    }
}
