//! Makes a folder with a job that works as it is, for our owner to change.
//!
//! It is the one in examples/new, which is also inside this program. Only its
//! name is different.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::job::is_plain_name;

const MANIFEST: &str = "job.toml";
const FILES: [(&str, &str); 4] = [
    (MANIFEST, include_str!("../examples/new/job.toml")),
    ("code/train.py", include_str!("../examples/new/code/train.py")),
    ("code/checkpoint.py", include_str!("../examples/new/code/checkpoint.py")),
    ("code/work_unit.py", include_str!("../examples/new/code/work_unit.py")),
];
/// The line that says what the job is called there.
const NAME: &str = "name = \"spirals\"";

/// Makes the folder, and calls the job like it. Returns where its manifest is.
pub fn make(folder: &Path) -> Result<PathBuf> {
    // The folder where a node runs means nothing to our owner.
    ensure!(folder.is_absolute(), "write the whole path of the folder, from /");
    // It may hold the work of our owner, so nothing is ever added there.
    ensure!(!folder.exists(), "{} is already there: choose another name", folder.display());
    let name = folder.file_name().unwrap_or_default().to_string_lossy();
    ensure!(
        is_plain_name(&name),
        "the job will be called like its folder, and it cannot be called \"{name}\": use only \
         letters without accents, digits, \"-\" and \"_\""
    );

    let name = format!("name = \"{name}\"");
    for (path, content) in FILES {
        write(&folder.join(path), &content.replace(NAME, &name))?;
    }
    Ok(folder.join(MANIFEST))
}

fn write(file: &Path, content: &str) -> Result<()> {
    let folder = file.parent().context("a file is always in a folder")?;
    let written = fs::create_dir_all(folder).and_then(|()| fs::write(file, content));
    written.with_context(|| format!("cannot write {}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Manifest;
    use crate::quantity::Size;
    use crate::store::Store;

    #[test]
    fn a_new_job_is_called_like_its_folder_and_has_all_the_files_of_the_example() {
        let place = tempfile::tempdir().unwrap();
        let manifest = make(&place.path().join("not/yet/there/cats-2")).unwrap();
        assert_eq!(manifest, place.path().join("not/yet/there/cats-2/job.toml"));

        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/new/job.toml");
        let [new, example] = [manifest, example].map(|path| Manifest::read(&path).unwrap());
        assert_eq!((&*new.job.name, &*example.job.name), ("cats-2", "spirals"));
        let store = Store::open(place.path().join("store"), Size::gigabytes(1)).unwrap();
        let files = |job: &Manifest| job.collect_files(&store).unwrap();
        assert_eq!(files(&new), files(&example));
    }

    #[test]
    fn nothing_that_is_already_there_is_touched() {
        let place = tempfile::tempdir().unwrap();
        let work = place.path().join("job.toml");
        fs::write(&work, "the work of our owner").unwrap();
        for taken in [place.path(), &work] {
            let error = make(taken).unwrap_err().to_string();
            assert!(error.contains("is already there"), "{error}");
        }
        assert_eq!(fs::read_to_string(&work).unwrap(), "the work of our owner");
    }

    #[test]
    fn a_folder_that_cannot_give_its_name_to_a_job_is_refused() {
        let place = tempfile::tempdir().unwrap();
        for (folder, reason) in [
            ("two words", "cannot be called \"two words\""),
            ("città", "cannot be called \"città\""),
            ("x/..", "cannot be called \"\""),
        ] {
            let error = make(&place.path().join(folder)).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
        assert_eq!(fs::read_dir(place.path()).unwrap().count(), 0);
        let error = make(Path::new("cats")).unwrap_err().to_string();
        assert!(error.contains("the whole path"), "{error}");
    }

    /// Every example has a copy, so that each of them is complete.
    #[test]
    fn the_scripts_that_the_examples_share_are_the_same() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        let read = |path: &str| fs::read_to_string(examples.join(path)).unwrap();
        let work_unit = read("unet/code/work_unit.py");
        assert_eq!(read("new/code/work_unit.py"), work_unit);
        assert_eq!(read("yolo/code/work_unit.py"), work_unit);
        assert_eq!(read("new/code/checkpoint.py"), read("unet/code/checkpoint.py"));
    }
}
