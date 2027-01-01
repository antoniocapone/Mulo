//! What a job is: the manifest its author writes and the work units it becomes.
//!
//! Nothing here knows what a job computes. A work unit is a program that reads
//! files from `/job` and `/in`, and writes files to `/out`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::slice;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::best::Goal;
use crate::errands::Instructions;
use crate::job_settings::{self, JobSettings};
use crate::libraries::{self, Libraries};
use crate::quantity::{Size, TimeSpan};
use crate::store::{FileHash, Store};
use crate::text::printable;
use crate::units::{self, Division};

/// This is a month of work for a machine, if each takes half a minute. With a
/// number that is too large by mistake, the node would run out of memory.
pub const MOST_UNITS: u32 = 100_000;
/// Far more than anyone writes in a manifest.
const LARGEST_MANIFEST: Size = Size(1 << 20);

/// The file that describes a job, such as `examples/unet/train.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub job: Program,
    /// What its owner may want to change from one attempt to the next.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: JobSettings,
    /// Files and folders that the units find in `/in`, each under its name.
    #[serde(default)]
    pub inputs: BTreeMap<String, PathBuf>,
    /// What was in the inputs when this was written, if it is in a recipe.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checksums: BTreeMap<String, FileHash>,
    pub work: Work,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub verify: Verify,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub name: String,
    /// One of the images that the workers' owners have approved.
    pub image: String,
    /// What the scripts use besides what is in the image, such as `timm>=1`.
    #[serde(default)]
    pub libraries: Vec<String>,
    /// Which version to get of these and of those that they need, each like
    /// `timm==1.0.32`. Without this, it is the latest that fits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<String>,
    /// The folder with the scripts, which the units find in `/job`.
    pub code: PathBuf,
    pub run: Vec<String>,
    /// Lets the units agree on random choices.
    #[serde(default)]
    pub seed: u64,
}

/// How a job is split into units.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Work {
    /// Units that do not depend on each other.
    Map {
        units: u32,
        /// The inputs of which each unit gets only a part, such as `images/*`.
        #[serde(default)]
        divide: Vec<String>,
    },
    /// The units of a round all start from the same state. The states they
    /// arrive at are averaged, and the next round starts from there.
    Rounds {
        rounds: u32,
        units: u32,
        /// The result that holds the state, such as `checkpoint.safetensors`.
        state: String,
        #[serde(default)]
        divide: Vec<String>,
        /// Which state to keep besides the last, if any, such as `lowest loss`.
        #[serde(default)]
        best: Option<Goal>,
        /// After how many rounds in a row that are no better the training ends, if
        /// it does not have to do all of them.
        #[serde(default)]
        patience: Option<u32>,
    },
}

/// What a machine has to accept before it can run a unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Needs {
    pub image: String,
    /// Missing if the image is enough.
    pub libraries: Option<Libraries>,
    /// How much space there must be for the files that it brings.
    pub files: Size,
    pub limits: Limits,
}

/// How much of a machine a unit needs. It is stopped if it takes more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub gpu: GpuUse,
    pub cpus: u32,
    pub memory: Size,
    /// How much of its memory the GPU must have free, if the job says it. Nobody can keep
    /// a unit from taking more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<Size>,
    pub timeout: TimeSpan,
    /// The most a unit may write to `/out`.
    pub results: Size,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuUse {
    Never,
    /// Units run on the GPU of the machines that lend one.
    Preferred,
    Required,
}

/// How the requester makes sure that results are right.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Verify {
    /// The share of units, from 0 to 1, that a second machine repeats.
    pub replicate: f64,
    /// How far apart the results of different kinds of machine may be. Without
    /// it, only machines of the same kind are compared, and they must agree
    /// exactly.
    pub tolerance: Option<f64>,
    /// A command that fails when a result is wrong. It finds the result in
    /// `/in/result`, next to everything the unit itself received.
    pub check: Option<Vec<String>>,
}

/// Everything a worker needs to know to run one piece of a job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkUnit {
    pub job: String,
    pub unit: u32,
    pub units: u32,
    pub round: u32,
    pub seed: u64,
    pub needs: Needs,
    pub run: Vec<String>,
    pub files: Arc<[UnitFile]>,
    /// How the job goes on if its requester is away, unless it has to wait for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errand: Option<Instructions>,
}

impl WorkUnit {
    /// What to call it when speaking to our owner, such as `unit 0 of unet-train-5d1c9a02`.
    pub fn describe(&self) -> String {
        format!("unit {} of {}", self.unit, printable(&self.job))
    }

    /// The files that whoever runs it has to have, with those that it may need later.
    pub fn files_to_bring(&self) -> Cow<'_, [UnitFile]> {
        match self.errand.as_ref().and_then(|errand| errand.best.as_ref()) {
            None => Cow::Borrowed(&*self.files),
            Some(best) => Cow::Owned([&*self.files, slice::from_ref(best)].concat()),
        }
    }
}

/// A file that a unit reads or writes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitFile {
    /// For a file to read, where the unit finds it, such as `job/train.py`.
    /// For a result, its path inside `/out`.
    pub path: String,
    pub hash: FileHash,
    pub size: u64,
}

/// How much space these files take. Other nodes say how large theirs are, so
/// the numbers may be absurd: they must not start again from zero.
pub fn total_size<'a>(files: impl IntoIterator<Item = &'a UnitFile>) -> u64 {
    files.into_iter().fold(0, |total, file| total.saturating_add(file.size))
}

impl Default for Limits {
    /// A common laptop, with 4 processors and 8 GB of memory, lends this much
    /// before its owner has chosen anything.
    fn default() -> Limits {
        Limits {
            gpu: GpuUse::Preferred,
            cpus: 2,
            memory: Size::gigabytes(2),
            gpu_memory: None,
            timeout: TimeSpan::minutes(15),
            results: Size::gigabytes(1),
        }
    }
}

impl Manifest {
    /// Whether this file looks like a manifest, even if it has mistakes.
    pub fn seems_to_be(path: &Path) -> bool {
        let is_candidate = path.extension().is_some_and(|ending| ending == "toml");
        let text = is_candidate.then(|| read_text(path).ok()).flatten();
        text.is_some_and(|text| text.lines().any(|line| line.trim() == "[job]"))
    }

    /// Reads a manifest for an owner who may want its rounds split into another
    /// number of units, or some of its settings to be others.
    pub fn read_with(path: &Path, units: Option<u32>, settings: &JobSettings) -> Result<Manifest> {
        let mut manifest = Manifest::read(path)?;
        job_settings::change(&mut manifest.settings, settings)?;
        units.map(|units| manifest.split_into(units)).transpose()?;
        Ok(manifest)
    }

    fn split_into(&mut self, chosen: u32) -> Result<()> {
        check_number_of_units(chosen)?;
        match &mut self.work {
            Work::Rounds { units, .. } => *units = chosen,
            Work::Map { units, .. } => ensure!(
                *units == chosen,
                "only a job with rounds can be split into another number of units. What each unit \
                 of \"{}\" does may depend on how many there are, so change \"units\" in its manifest",
                self.job.name
            ),
        }
        Ok(())
    }

    /// Reads and checks a manifest. The paths in it are relative to its folder.
    pub fn read(path: &Path) -> Result<Manifest> {
        // The folder where the node runs means nothing to our owner.
        ensure!(path.is_absolute(), "write the whole path of the manifest, from /");
        let text = read_text(path)
            .with_context(|| format!("cannot read the manifest {}", path.display()))?;
        let mut manifest = Manifest::parse(&text)
            .with_context(|| format!("there is a mistake in {}", path.display()))?;

        let folder = path.parent().unwrap_or(Path::new("."));
        manifest.job.code = folder.join(&manifest.job.code);
        for input in manifest.inputs.values_mut() {
            *input = folder.join(&input);
        }
        Ok(manifest)
    }

    fn parse(text: &str) -> Result<Manifest> {
        let manifest: Manifest = toml::from_str(text)?;
        ensure!(is_plain_name(&manifest.job.name), "the job's name must be a plain word");
        ensure!(!manifest.job.run.is_empty(), "\"run\" must say which program to start");
        job_settings::check(&manifest.job.run, &manifest.settings)?;
        for library in &manifest.job.libraries {
            libraries::name_in(library)?;
        }
        for library in &manifest.job.versions {
            libraries::check_version(library)?;
        }
        check_number_of_units(manifest.units_per_round())?;
        ensure!(manifest.rounds() > 0, "\"rounds\" must be at least 1");
        ensure!(manifest.patience() != Some(0), "\"patience\" must be at least 1 round");
        ensure!(
            manifest.patience().is_none() || manifest.best().is_some(),
            "\"patience\" does not say what a training has to get better at: write \"best\" too, \
             for example best = \"lowest loss\""
        );
        ensure!(manifest.limits.cpus > 0, "\"cpus\" must be at least 1");
        ensure!(
            manifest.limits.gpu_memory.is_none() || manifest.limits.gpu != GpuUse::Never,
            "\"gpu_memory\" makes no sense with gpu = \"never\""
        );
        ensure!(
            (0.0..=1.0).contains(&manifest.verify.replicate),
            "\"replicate\" must be between 0 (repeat nothing) and 1 (repeat everything)"
        );
        ensure!(
            manifest.verify.tolerance.is_none() || matches!(manifest.work, Work::Map { .. }),
            "\"tolerance\" does not work with rounds: training amplifies rounding differences, \
             so honest machines end up far apart. Use \"check\" instead"
        );
        for name in manifest.inputs.keys() {
            ensure!(is_plain_name(name), "the input \"{name}\" must be named with a plain word");
            ensure!(name != "result", "the name \"result\" is reserved for \"check\"");
        }
        for pattern in manifest.divide() {
            units::check_pattern(pattern, &manifest)?;
        }
        Ok(manifest)
    }

    /// Whether its units work in rounds, as in a training.
    pub fn has_rounds(&self) -> bool {
        matches!(self.work, Work::Rounds { .. })
    }

    pub fn rounds(&self) -> u32 {
        match self.work {
            Work::Map { .. } => 1,
            Work::Rounds { rounds, .. } => rounds,
        }
    }

    pub fn units_per_round(&self) -> u32 {
        match self.work {
            Work::Map { units, .. } | Work::Rounds { units, .. } => units,
        }
    }

    /// What a machine that does all of it does one after the other: its rounds, or else its
    /// independent units.
    pub fn parts(&self) -> u32 {
        if self.has_rounds() { self.rounds() } else { self.units_per_round() }
    }

    /// What our owner calls one of those: `round 3`, or `unit 3`.
    pub fn describe_part(&self, number: u32) -> String {
        if self.has_rounds() { format!("round {number}") } else { format!("unit {number}") }
    }

    /// The same job without these inputs, which are not there yet.
    pub fn without(&self, inputs: &BTreeSet<String>) -> Manifest {
        let mut manifest = self.clone();
        manifest.inputs.retain(|name, _| !inputs.contains(name));
        // Nobody can divide the data before all of them are there.
        match &mut manifest.work {
            Work::Map { divide, .. } | Work::Rounds { divide, .. } => divide.clear(),
        }
        manifest
    }

    /// Whether one machine at a time does all of it. Otherwise it is split.
    pub fn is_whole(&self) -> bool {
        self.units_per_round() == 1
    }

    /// What our owner calls one of its units: `unit 3`, or `round 3, unit 0`.
    pub fn describe_unit(&self, round: u32, unit: u32) -> String {
        match self.work {
            Work::Map { .. } => format!("unit {unit}"),
            Work::Rounds { .. } => format!("round {round}, unit {unit}"),
        }
    }

    /// The inputs of which each unit gets only a part.
    pub fn divide(&self) -> &[String] {
        match &self.work {
            Work::Map { divide, .. } | Work::Rounds { divide, .. } => divide,
        }
    }

    /// The result that holds the state, if the job has rounds.
    pub fn state(&self) -> Option<&str> {
        match &self.work {
            Work::Map { .. } => None,
            Work::Rounds { state, .. } => Some(state),
        }
    }

    /// What makes a round the best, if the job looks for it.
    pub fn best(&self) -> Option<&Goal> {
        match &self.work {
            Work::Map { .. } => None,
            Work::Rounds { best, .. } => best.as_ref(),
        }
    }

    /// After how many rounds that are no better the training ends, if it can end early.
    pub fn patience(&self) -> Option<u32> {
        match self.work {
            Work::Map { .. } => None,
            Work::Rounds { patience, .. } => patience,
        }
    }

    /// What a machine has to accept to run a unit of this job, which brings
    /// these files.
    pub fn needs(&self, files: &[UnitFile]) -> Result<Needs> {
        Ok(Needs {
            image: self.job.image.clone(),
            libraries: Libraries::among(files, &self.job.libraries)?,
            files: units::room_for(files),
            limits: self.limits.clone(),
        })
    }

    /// Finds the job's scripts and inputs, and the path that a unit will see for each.
    fn find_sources(&self) -> Result<Vec<(PathBuf, String)>> {
        let mut sources = find_files(&self.job.code, "job")?;
        ensure!(!sources.is_empty(), "there are no scripts in {}", self.job.code.display());
        for (name, path) in &self.inputs {
            sources.extend(find_files(path, &format!("in/{name}"))?);
        }
        // Better to know now than when everything is copied.
        Division::of(self, sources.iter().map(|(_, path)| path.as_str()))?;
        Ok(sources)
    }

    /// Looks at the job's scripts and inputs without reading them. So it says how large
    /// they are, and all of them have the same hash.
    pub fn measure_files(&self) -> Result<Vec<UnitFile>> {
        let hash = FileHash::of(b"");
        let measure =
            |(source, path): (PathBuf, String)| UnitFile { path, hash, size: size_of(&source) };
        Ok(self.find_sources()?.into_iter().map(measure).collect())
    }

    /// Copies the job's scripts and inputs into the store.
    pub fn collect_files(&self, store: &Store) -> Result<Vec<UnitFile>> {
        let sources = self.find_sources()?;
        store.check_room_for(sources.iter().map(|(source, _)| size_of(source)).sum())?;
        let add = |(source, path): (PathBuf, String)| {
            let (hash, size) = store.add_file(&source)?;
            Ok(UnitFile { path, hash, size })
        };
        sources.into_iter().map(add).collect()
    }
}

impl UnitFile {
    /// The path, if it stays inside the folder it is relative to. Paths come
    /// from other nodes, so they cannot be trusted.
    pub fn safe_path(&self) -> Result<&Path> {
        let path = Path::new(&self.path);
        let is_inside = path.components().all(|part| matches!(part, Component::Normal(_)));
        // "a//b" and "a/b/" are "a/b" too, but whoever compares the texts would
        // not notice.
        let is_simple = path.components().collect::<PathBuf>().as_os_str() == path.as_os_str();
        ensure!(
            is_inside && is_simple && !self.path.is_empty(),
            "\"{}\" is not a safe path",
            printable(&self.path)
        );
        Ok(path)
    }
}

fn check_number_of_units(units: u32) -> Result<()> {
    ensure!((1..=MOST_UNITS).contains(&units), "\"units\" must be between 1 and {MOST_UNITS}");
    Ok(())
}

/// Reads the text of a manifest, or of what our owner takes for one. Without a
/// limit, something that never ends would fill the memory of this machine.
fn read_text(path: &Path) -> Result<String> {
    let details = fs::metadata(path)?;
    ensure!(details.is_file(), "it is not a file");
    ensure!(details.len() <= LARGEST_MANIFEST.0, "it is larger than {LARGEST_MANIFEST}");
    let mut text = String::new();
    // Some files of Linux say that they are empty, and are endless.
    File::open(path)?.take(LARGEST_MANIFEST.0).read_to_string(&mut text)?;
    Ok(text)
}

pub fn is_plain_name(name: &str) -> bool {
    let is_plain = |letter: char| letter.is_ascii_alphanumeric() || "-_".contains(letter);
    !name.is_empty() && name.chars().all(is_plain)
}

/// Finds a file, or all files in a folder, and the path that a unit will see
/// for each of them. `name` takes the place of the folder.
pub fn find_files(source: &Path, name: &str) -> Result<Vec<(PathBuf, String)>> {
    if !source.is_dir() {
        // Whoever opens a pipe waits until somebody writes there, maybe forever.
        ensure!(source.is_file() || !source.exists(), "{} is not a file", source.display());
        let path = match source.file_name() {
            Some(file_name) => format!("{name}/{}", file_name.to_string_lossy()),
            None => name.to_owned(),
        };
        return Ok(vec![(source.to_owned(), path)]);
    }

    let mut files = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if is_left_aside(&entry_name) {
            continue;
        }
        if entry.path().is_dir() {
            files.extend(find_files(&entry.path(), &format!("{name}/{entry_name}"))?);
        } else {
            files.extend(find_files(&entry.path(), name)?);
        }
    }
    files.sort_by(|(_, a), (_, b)| a.cmp(b));
    Ok(files)
}

/// Hidden files, and what Python leaves next to scripts, are not for the units.
pub fn is_left_aside(name: &str) -> bool {
    name.starts_with('.') || name == "__pycache__"
}

/// A file that cannot be read counts nothing here: the error comes when it is
/// copied, and says more.
fn size_of(file: &Path) -> u64 {
    fs::metadata(file).map_or(0, |details| details.len())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

    const TRAINING: &str = r#"
        [job]
        name = "training"
        image = "torch"
        code = "code"
        run = ["python", "/job/train.py"]

        [work]
        kind = "rounds"
        rounds = 10
        units = 2
        state = "checkpoint.safetensors"
    "#;

    #[test]
    fn a_manifest_only_has_to_say_what_is_special_about_the_job() {
        let manifest = Manifest::parse(TRAINING).unwrap();
        assert_eq!((manifest.rounds(), manifest.units_per_round()), (10, 2));
        assert_eq!(manifest.limits, Limits::default());
    }

    #[test]
    fn the_manifests_in_the_documentation_are_right() {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let unet = ["unet/draw", "unet/train", "unet/sweep", "unet/infer"];
        for example in unet.into_iter().chain(["yolo/train", "yolo/find", "new/job"]) {
            Manifest::read(&project.join(format!("examples/{example}.toml"))).unwrap();
        }
        let page = fs::read_to_string(project.join("docs/manifest.md")).unwrap();
        let blocks = page.split("```toml").skip(1).map(|rest| rest.split("```").next().unwrap());
        let manifests: Vec<Manifest> = blocks.map(|text| Manifest::parse(text).unwrap()).collect();
        assert_eq!(manifests.len(), 2);
        // The page says that the limits it shows are the default ones.
        assert_eq!(manifests[1].limits, Limits::default());
    }

    #[test]
    fn a_number_of_units_that_no_node_could_keep_track_of_is_refused() {
        for units in ["0", "4000000000"] {
            let work = TRAINING.replace("units = 2", &format!("units = {units}"));
            let error = Manifest::parse(&work).unwrap_err().to_string();
            assert_eq!(error, "\"units\" must be between 1 and 100000");
        }
    }

    #[test]
    fn only_rounds_can_be_split_in_another_way_than_the_manifest_says() {
        let split = |text: &str, units| {
            let mut manifest = Manifest::parse(text).unwrap();
            manifest.split_into(units).map(|()| manifest.units_per_round())
        };
        assert_eq!(split(TRAINING, 1).unwrap(), 1);
        assert_eq!(split(TRAINING, 5).unwrap(), 5);
        assert!(split(TRAINING, 0).unwrap_err().to_string().contains("between 1 and 100000"));

        let independent = TRAINING.replace("\"rounds\"", "\"map\"").replace("rounds = 10", "");
        let independent = independent.replace("state = \"checkpoint.safetensors\"", "");
        let error = split(&independent, 1).unwrap_err().to_string();
        assert!(error.ends_with("so change \"units\" in its manifest"), "{error}");
        assert_eq!(split(&independent, 2).unwrap(), 2, "this changes nothing");
    }

    #[test]
    fn only_a_small_file_is_read_as_a_manifest() {
        let folder = tempfile::tempdir().unwrap();
        let (large, device) = (folder.path().join("large.toml"), folder.path().join("null.toml"));
        fs::write(&large, "[job]\n".repeat(200_000)).unwrap();
        symlink("/dev/null", &device).unwrap();
        for (path, reason) in [(large, "it is larger than 1MB"), (device, "it is not a file")] {
            let error = format!("{:#}", Manifest::read(&path).unwrap_err());
            assert!(error.ends_with(reason), "{error}");
            assert!(!Manifest::seems_to_be(&path));
        }
    }

    #[test]
    fn a_misspelled_word_in_a_manifest_is_not_ignored() {
        let error = Manifest::parse(&TRAINING.replace("rounds =", "round =")).unwrap_err();
        assert!(format!("{error:#}").contains("round"), "{error:#}");
    }

    #[test]
    fn a_manifest_can_only_name_libraries_as_pypi_does() {
        let with = |library: &str| {
            let libraries = format!("libraries = [\"{library}\"]\ncode =");
            Manifest::parse(&TRAINING.replace("code =", &libraries))
        };
        assert_eq!(with("timm>=1").unwrap().job.libraries, ["timm>=1"]);
        let error = with("http://evil/timm.whl").unwrap_err();
        assert!(format!("{error:#}").contains("is not a library"), "{error:#}");
        // Whoever writes an option among the versions could send pip elsewhere.
        let option = "versions = [\"--index-url=http://evil\"]\ncode =";
        let error = Manifest::parse(&TRAINING.replace("code =", option)).unwrap_err();
        assert!(format!("{error:#}").contains("is not an exact version"), "{error:#}");
    }

    #[test]
    fn a_manifest_can_only_divide_its_inputs() {
        let with = |pattern: &str| {
            let inputs = "[inputs]\ndata = \"data\"\nstate = \"state\"";
            Manifest::parse(&format!("{TRAINING}\ndivide = [\"{pattern}\"]\n{inputs}"))
        };
        for right in ["data/*", "data/train/*", "data/*/*"] {
            assert_eq!(with(right).unwrap().divide(), [right]);
        }
        for (wrong, reason) in [
            ("data", "must end with \"/*\""),
            ("data/*.png", "must end with \"/*\""),
            ("date/*", "must begin with the name of an input"),
            ("*/*", "must begin with the name of an input"),
            ("data/part-*/*", "can only take the place of a whole name"),
            ("state/*", "begin with the same state"),
        ] {
            let error = with(wrong).unwrap_err().to_string();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn only_a_training_can_say_which_of_its_rounds_is_the_best() {
        let looking_for = |goal: &str| Manifest::parse(&format!("{TRAINING}\nbest = \"{goal}\""));
        let best = looking_for("lowest loss").unwrap().best().cloned().unwrap();
        assert_eq!(String::from(best), "lowest loss");
        assert!(Manifest::parse(TRAINING).unwrap().best().is_none());
        let error = format!("{:#}", looking_for("loss").unwrap_err());
        assert!(error.contains("write it like \"lowest loss\""), "{error}");

        let independent = TRAINING.replace("\"rounds\"", "\"map\"").replace("rounds = 10", "");
        let independent = independent.replace("state = \"checkpoint.safetensors\"", "");
        assert!(Manifest::parse(&independent).is_ok(), "{independent}");
        assert!(Manifest::parse(&format!("{independent}\nbest = \"lowest loss\"")).is_err());
    }

    #[test]
    fn whoever_wants_patience_says_what_has_to_get_better() {
        let with = |lines: &str| Manifest::parse(&format!("{TRAINING}\n{lines}"));
        let patient = with("best = \"lowest loss\"\npatience = 3").unwrap();
        assert_eq!(patient.patience(), Some(3));
        assert_eq!(with("best = \"lowest loss\"").unwrap().patience(), None);
        for (wrong, reason) in [
            ("patience = 3", "write \"best\" too"),
            ("best = \"lowest loss\"\npatience = 0", "must be at least 1 round"),
        ] {
            let error = format!("{:#}", with(wrong).unwrap_err());
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn tolerance_is_refused_where_it_would_accuse_honest_workers() {
        let with_tolerance = format!("{TRAINING}\n[verify]\ntolerance = 0.01");
        assert!(Manifest::parse(&with_tolerance).is_err());
    }

    /// Writes a small job to the disk, with everything it needs.
    fn job_in(folder: &Path) -> Manifest {
        for file in ["code/train.py", "code/parts/net.py", "code/.secret", "data/a.npy", "one.csv"]
        {
            let path = folder.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        let inputs = "[inputs]\ndata = \"data\"\ntable = \"one.csv\"";
        fs::write(folder.join("job.toml"), format!("{TRAINING}\n{inputs}")).unwrap();
        Manifest::read(&folder.join("job.toml")).unwrap()
    }

    #[test]
    fn scripts_and_inputs_go_where_the_unit_looks_for_them() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("store"), Size::gigabytes(1)).unwrap();
        let job = job_in(folder.path());
        let files = job.collect_files(&store).unwrap();
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(
            paths,
            ["job/parts/net.py", "job/train.py", "in/data/a.npy", "in/table/one.csv"]
        );
        // Whoever only wants to know how large they are finds the same.
        let look = |files: Vec<UnitFile>| {
            files.into_iter().map(|file| (file.path, file.size)).collect::<Vec<_>>()
        };
        assert_eq!(look(job.measure_files().unwrap()), look(files));
    }

    #[test]
    fn a_job_with_too_much_data_is_refused_before_anything_is_copied() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("store"), Size(30)).unwrap();
        assert!(job_in(folder.path()).collect_files(&store).is_err());
        assert_eq!(fs::read_dir(folder.path().join("store")).unwrap().count(), 0);
    }

    #[test]
    fn a_job_does_not_wait_for_a_pipe_among_its_data() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("store"), Size::gigabytes(1)).unwrap();
        let job = job_in(folder.path());
        let pipe = folder.path().join("data/pipe");
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let (tell, hear) = mpsc::channel();
        thread::spawn(move || tell.send(job.collect_files(&store)));
        let files = hear.recv_timeout(Duration::from_secs(5)).expect("it waits forever");
        assert_eq!(files.unwrap_err().to_string(), format!("{} is not a file", pipe.display()));
    }

    #[test]
    fn data_that_cannot_be_divided_are_refused_before_anything_is_copied() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("store"), Size::gigabytes(1)).unwrap();
        let mut job = job_in(folder.path());
        let Work::Rounds { divide, .. } = &mut job.work else { unreachable!() };
        divide.push("data/*".into());
        let error = job.collect_files(&store).unwrap_err().to_string();
        assert!(error.starts_with("2 units cannot share 1 item in data/*"), "{error}");
        assert_eq!(fs::read_dir(folder.path().join("store")).unwrap().count(), 0);
    }
}
