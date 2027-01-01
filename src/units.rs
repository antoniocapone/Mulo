//! Splits a round into its units, and divides the data of the job among them.
//!
//! Most jobs give all their files to every unit. But with a pattern such as
//! `pictures/*`, an author can say what to divide, so that a machine receives
//! only what its units read. Whatever matches is an item, which a single unit
//! gets: a file, or a folder with all that it holds.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};

use crate::job::{Manifest, Needs, UnitFile, Work, WorkUnit, total_size};
use crate::job_settings;
use crate::quantity::{Size, count};

/// Where the units of a round find the state left by the previous one.
const STATE_FOLDER: &str = "in/state/";

/// The units of a round. They differ only in their number and in their files.
pub struct Units {
    /// What is the same for all of them, also among the files.
    common: WorkUnit,
    /// The files that only one of them gets, unit by unit.
    parts: Vec<Vec<UnitFile>>,
}

/// Which unit gets each item. This only depends on their names, so every round
/// divides them in the same way, and so does a job that goes on after a stop.
pub struct Division<'a> {
    patterns: &'a [String],
    units: u32,
    unit_of: BTreeMap<String, u32>,
}

impl Units {
    /// The units of a round of this job, which others know by this `name`.
    pub fn new(job: &Manifest, name: &str, round: u32, files: Vec<UnitFile>) -> Result<Units> {
        let units = job.units_per_round();
        let (for_all, parts) = divide(files, job.divide(), units)?;
        // A machine says whether it accepts a unit before it knows which one it
        // gets. So all of them need as much room as the largest.
        let largest = parts.iter().max_by_key(|part| total_size(*part)).cloned();
        let needs = job.needs(&[for_all.as_slice(), &largest.unwrap_or_default()].concat())?;
        let common = WorkUnit {
            job: name.to_owned(),
            unit: 0,
            units,
            round,
            seed: job.job.seed,
            needs,
            run: job_settings::fill_in(&job.job.run, &job.settings),
            files: for_all.into(),
            errand: None,
        };
        Ok(Units { common, parts })
    }

    pub fn count(&self) -> u32 {
        self.common.units
    }

    /// What the other machines call their job.
    pub fn name(&self) -> &str {
        &self.common.job
    }

    /// The number of their round.
    pub fn round(&self) -> u32 {
        self.common.round
    }

    /// How many bytes a unit brings: those of the state, which are others in every round,
    /// and those that stay the same.
    pub fn sizes(&self) -> (u64, u64) {
        let files = self.unit(0).files;
        let is_state = |file: &&UnitFile| file.path.starts_with(STATE_FOLDER);
        let state = total_size(files.iter().filter(is_state));
        (state, total_size(files.iter()) - state)
    }

    /// What a machine has to accept before it can run any of them.
    pub fn needs(&self) -> &Needs {
        &self.common.needs
    }

    /// Everything that a worker needs to know to run the unit with this number.
    pub fn unit(&self, number: u32) -> WorkUnit {
        let (for_all, part) = (&self.common.files, &self.parts[number as usize]);
        // These lists may be long. So there is only one if they are all the
        // same, and otherwise each is made only when its unit starts.
        let files = match part.as_slice() {
            [] => for_all.clone(),
            part => for_all.iter().chain(part).cloned().collect(),
        };
        WorkUnit { unit: number, files, ..self.common.clone() }
    }
}

/// Splits files into those that all units get, and those that only one of them gets.
fn divide(
    files: Vec<UnitFile>,
    patterns: &[String],
    units: u32,
) -> Result<(Vec<UnitFile>, Vec<Vec<UnitFile>>)> {
    let paths = files.iter().map(|file| file.path.as_str());
    let division = Division::among(units, patterns, paths)?;
    let (mut for_all, mut parts) = (Vec::new(), vec![Vec::new(); units as usize]);
    for file in files {
        match division.unit_for(&file.path) {
            Some(unit) => parts[unit as usize].push(file),
            None => for_all.push(file),
        }
    }
    Ok((for_all, parts))
}

/// The files of a single unit, for whoever does one after the other.
pub fn files_for(
    unit: u32,
    units: u32,
    patterns: &[String],
    files: Vec<UnitFile>,
) -> Result<Vec<UnitFile>> {
    let (for_all, mut parts) = divide(files, patterns, units)?;
    ensure!(unit < units, "there is no unit {unit}");
    Ok([for_all, parts.swap_remove(unit as usize)].concat())
}

/// What the other machines call a job. This changes whenever it goes on, so that two
/// receipts for the same unit do not look like copies.
pub fn new_name(job: &Manifest) -> String {
    format!("{}-{:08x}", job.job.name, rand::random::<u32>())
}

/// The same files, but with this state. It is the result with this name.
pub fn with_state(files: &[UnitFile], name: &str, state: &UnitFile) -> Vec<UnitFile> {
    let others = files.iter().filter(|file| !file.path.starts_with(STATE_FOLDER));
    let state = UnitFile { path: format!("{STATE_FOLDER}{name}"), ..state.clone() };
    others.cloned().chain([state]).collect()
}

/// How much room a machine needs for these files. People will read it, so it is in whole
/// megabytes.
pub fn room_for(files: &[UnitFile]) -> Size {
    Size(total_size(files).next_multiple_of(1 << 20))
}

impl<'a> Division<'a> {
    /// Deals the items among these files like cards, one to each unit in turn.
    pub fn of<'b>(
        job: &'a Manifest,
        paths: impl IntoIterator<Item = &'b str>,
    ) -> Result<Division<'a>> {
        Division::among(job.units_per_round(), job.divide(), paths)
    }

    fn among<'b>(
        units: u32,
        patterns: &'a [String],
        paths: impl IntoIterator<Item = &'b str>,
    ) -> Result<Division<'a>> {
        let paths: Vec<&str> = paths.into_iter().collect();
        for pattern in patterns {
            let finds_something = paths.iter().any(|path| item_in(path, pattern).is_some());
            ensure!(finds_something, "there is nothing to divide in {pattern}");
        }
        let items = paths.iter().filter_map(|path| item_of(path, patterns));
        let mut items = Vec::from_iter(items.collect::<BTreeSet<&str>>());
        ensure!(
            patterns.is_empty() || items.len() >= units as usize,
            "{} cannot share {} in {}: each needs at least one, which is a file or a whole folder",
            count(units, "unit"),
            count(items.len() as u32, "item"),
            patterns.join(" and ")
        );
        // Their names may alternate, as `0001-left` and `0001-right` do. In that
        // order, one of two units would only get what is on the left.
        items.sort_by_cached_key(|item| *blake3::hash(item.as_bytes()).as_bytes());
        let unit_of = items.into_iter().map(str::to_owned).zip((0..units).cycle()).collect();
        Ok(Division { patterns, units, unit_of })
    }

    /// The only unit that gets this file, unless all of them do.
    fn unit_for(&self, path: &str) -> Option<u32> {
        item_of(path, self.patterns).map(|item| self.unit_of[item])
    }

    /// What is divided, in a few words, if anything is.
    pub fn describe(&self) -> Option<String> {
        let (items, units) = (count(self.unit_of.len() as u32, "item"), count(self.units, "unit"));
        let is_divided = !self.patterns.is_empty() && self.units > 1;
        is_divided
            .then(|| format!("dividing {items} in {} among {units}", self.patterns.join(" and ")))
    }

    /// A text that changes if any unit would get other items than now. There is
    /// none if nothing is divided.
    pub fn fingerprint(&self) -> Result<Option<String>> {
        if self.patterns.is_empty() {
            return Ok(None);
        }
        Ok(Some(blake3::hash(&serde_json::to_vec(&self.unit_of)?).to_string()))
    }
}

/// Fails if this pattern would make no sense in the `divide` of a job.
pub fn check_pattern(pattern: &str, job: &Manifest) -> Result<()> {
    let folders = pattern.strip_suffix("/*").unwrap_or_default();
    ensure!(
        !folders.is_empty(),
        "\"{pattern}\" in \"divide\" must end with \"/*\", which means all that is there"
    );
    let input = folders.split('/').next().unwrap_or_default();
    ensure!(
        job.inputs.contains_key(input),
        "\"{pattern}\" in \"divide\" must begin with the name of an input"
    );
    ensure!(
        input != "state" || matches!(job.work, Work::Map { .. }),
        "all units of a round begin with the same state, so \"divide\" cannot name it"
    );
    ensure!(
        folders.split('/').all(|name| name == "*" || !name.contains('*')),
        "in \"{pattern}\", a star can only take the place of a whole name"
    );
    Ok(())
}

/// The item that a file belongs to, or nothing if none of the patterns wants it.
fn item_of<'a>(path: &'a str, patterns: &[String]) -> Option<&'a str> {
    patterns.iter().find_map(|pattern| item_in(path, pattern))
}

/// The item that a file belongs to, if it matches this pattern. For `images/*`
/// and the file `in/images/0001.left.png`, it is `0001`. What comes after the
/// first dot does not count, so that `labels/0001.txt` belongs to the same one.
fn item_in<'a>(path: &'a str, pattern: &str) -> Option<&'a str> {
    let mut names = path.strip_prefix("in/")?.split('/');
    let mut name = "";
    for wanted in pattern.split('/') {
        name = names.next()?;
        if wanted != "*" && wanted != name {
            return None;
        }
    }
    name.split('.').next()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::tests::{TRAINING, manifest};

    /// A job that divides these, and has an input for each of them.
    fn job(patterns: &[&str], units: u32) -> Manifest {
        let mut job = manifest(TRAINING);
        let Work::Rounds { units: number, divide, .. } = &mut job.work else { unreachable!() };
        *number = units;
        *divide = patterns.iter().map(ToString::to_string).collect();
        for pattern in patterns {
            let input = pattern.split('/').next().unwrap();
            job.inputs.insert(input.into(), input.into());
        }
        job
    }

    /// The files that each unit gets. All of them have the same size.
    fn parts(job: &Manifest, paths: &[&str]) -> Vec<Vec<String>> {
        let file = |path: &&str| UnitFile {
            path: path.to_string(),
            hash: "0".repeat(64).parse().unwrap(),
            size: 1,
        };
        let units = Units::new(job, "job", 0, paths.iter().map(file).collect()).unwrap();
        let paths = |unit| units.unit(unit).files.iter().map(|file| file.path.clone()).collect();
        (0..units.count()).map(paths).collect()
    }

    #[test]
    fn each_state_takes_the_place_of_the_one_before() {
        let file = |path: &str, size| {
            let hash = "0".repeat(64).parse().unwrap();
            UnitFile { path: path.into(), hash, size }
        };
        let inputs = [file("job/train.py", 1), file("in/data/state.safetensors", 2)];
        let first = with_state(&inputs, "state.safetensors", &file("state.safetensors", 3));
        assert_eq!(first[..2], inputs);
        assert_eq!(first[2..], [file("in/state/state.safetensors", 3)]);
        let second = with_state(&first, "state.safetensors", &file("state.safetensors", 4));
        assert_eq!(second, [&inputs[..], &[file("in/state/state.safetensors", 4)]].concat());
    }

    fn error(job: &Manifest, paths: &[&str]) -> String {
        Division::of(job, paths.iter().copied()).err().unwrap().to_string()
    }

    /// The files `0` to `999` in a folder.
    fn thousand(folder: &str) -> Vec<String> {
        (0..1000).map(|number| format!("in/{folder}/{number:03}.png")).collect()
    }

    fn as_paths(files: &[String]) -> Vec<&str> {
        files.iter().map(String::as_str).collect()
    }

    #[test]
    fn everybody_gets_what_is_not_divided() {
        let paths = ["job/train.py", "in/test/a.png", "in/state/a.safetensors", "libraries/a.py"];
        assert_eq!(parts(&job(&[], 2), &paths), [paths, paths]);
        let pictures = ["in/train/a.png", "in/train/b.png"];
        let units = parts(&job(&["train/*"], 2), &[&paths[..], &pictures].concat());
        for unit in &units {
            assert_eq!((&unit[..4], unit.len()), (&paths.map(String::from)[..], 5));
        }
        assert_ne!(units[0], units[1]);
    }

    #[test]
    fn every_item_goes_to_one_unit_and_all_units_get_as_many() {
        let files = thousand("train");
        let units = parts(&job(&["train/*"], 4), &as_paths(&files));
        assert_eq!(units.iter().map(Vec::len).collect::<Vec<_>>(), [250; 4]);
        let mut together = units.concat();
        together.sort();
        assert_eq!(together, files);
    }

    #[test]
    fn a_single_unit_gets_all_the_items() {
        let (job, files) = (job(&["a/*"], 1), ["in/a/1", "in/a/2"]);
        assert_eq!(parts(&job, &files), [files]);
        assert_eq!(Division::of(&job, files).unwrap().describe(), None);
    }

    #[test]
    fn what_has_the_same_name_goes_together() {
        let images = thousand("images");
        let label_of = |image: &String| image.replace("images", "labels").replace("png", "old.txt");
        let labels = images.iter().map(label_of).collect();
        let files = [images, labels].concat();
        for unit in parts(&job(&["images/*", "labels/*"], 3), &as_paths(&files)) {
            let (images, labels) = unit.split_at(unit.len() / 2);
            assert_eq!(images.iter().map(label_of).collect::<Vec<_>>(), labels);
        }
        let several = ["in/data/1.image.npy", "in/data/1.mask.npy", "in/data/2.image.npy"];
        let units = parts(&job(&["data/*"], 2), &several);
        assert!(units.contains(&several[..2].iter().map(ToString::to_string).collect()));
    }

    #[test]
    fn a_folder_goes_to_a_unit_with_all_that_it_holds() {
        let paths = ["in/scans/1/a.png", "in/scans/1/more/b.png", "in/scans/2/a.png"];
        let units = parts(&job(&["scans/*"], 2), &paths);
        assert!(units.contains(&vec![paths[0].into(), paths[1].into()]));
    }

    #[test]
    fn a_star_for_each_level_divides_what_is_further_inside() {
        let data = ["in/data/data.yaml", "in/data/train/cat/1.png", "in/data/train/dog/2.png"];
        let everybody = "in/data/test/cat/1.png";
        let units = parts(&job(&["data/train/*/*"], 2), &[&data[..], &[everybody]].concat());
        for unit in units {
            assert_eq!(unit.len(), 3, "{unit:?}");
            assert!(unit.contains(&data[0].into()) && unit.contains(&everybody.into()));
        }
    }

    #[test]
    fn names_that_alternate_do_not_give_a_unit_only_one_kind() {
        let sides = (0..500).flat_map(|number| {
            ["left", "right"].map(|side| format!("in/eyes/{number:03}-{side}.png"))
        });
        let files: Vec<String> = sides.collect();
        for unit in parts(&job(&["eyes/*"], 2), &as_paths(&files)) {
            let left = unit.iter().filter(|path| path.contains("left")).count();
            assert!((150..350).contains(&left), "{left} of 500");
        }
    }

    /// Otherwise a job that goes on with a newer version of Mulo would leave some
    /// items out.
    #[test]
    fn items_are_always_divided_in_the_same_way() {
        let files = ["in/a/cat", "in/a/cow", "in/a/dog", "in/a/fox", "in/a/hen", "in/a/pig"];
        let units = parts(&job(&["a/*"], 2), &files);
        assert_eq!(units[0], ["in/a/cow", "in/a/fox", "in/a/hen"]);
    }

    #[test]
    fn a_unit_asks_for_as_much_room_as_the_largest_part_takes() {
        let file = |path: &str, megabytes: u64| UnitFile {
            path: path.into(),
            hash: "0".repeat(64).parse().unwrap(),
            size: megabytes << 20,
        };
        let files = vec![file("job/a.py", 1), file("in/a/1", 10), file("in/a/2", 70)];
        let units = Units::new(&job(&["a/*"], 2), "job", 0, files).unwrap();
        assert_eq!(units.needs().files.to_string(), "71MB");
        assert_eq!(units.unit(0).needs, units.unit(1).needs);
    }

    #[test]
    fn a_division_that_would_leave_a_unit_with_nothing_is_refused() {
        let error_of = |patterns: &[&str], paths: &[&str]| error(&job(patterns, 2), paths);
        let single = error_of(&["data/*"], &["in/data/all.npy"]);
        assert!(single.starts_with("2 units cannot share 1 item in data/*"), "{single}");
        let empty = error_of(&["a/*", "b/*"], &["in/a/1", "in/a/2"]);
        assert_eq!(empty, "there is nothing to divide in b/*");
    }

    #[test]
    fn a_division_changes_with_the_items_but_not_with_what_belongs_to_them() {
        let job = job(&["a/*"], 2);
        let of = |paths: &[&str]| {
            Division::of(&job, paths.iter().copied()).unwrap().fingerprint().unwrap()
        };
        let before = of(&["in/a/1.png", "in/a/2.png"]);
        assert!(before.is_some());
        assert_eq!(before, of(&["job/new.py", "in/a/1.png", "in/a/1.txt", "in/a/2.png"]));
        assert_ne!(before, of(&["in/a/1.png", "in/a/2.png", "in/a/3.png"]));
    }
}
