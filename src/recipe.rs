//! Keeps what a job was made from, next to its results.
//!
//! Owners go on changing their scripts, and months later nobody would know any
//! more how a network was made. So a job leaves its recipe: the scripts that its
//! units got, and a manifest that sends them again. The data may be large, so they
//! are not copied. The manifest says where they are, and has a checksum of each
//! input, to notice whether it has changed since.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::Local;
use serde::Serialize;
use serde_json::Value as Json;

use crate::job::{self, Manifest, UnitFile};
use crate::jobs::Job;
use crate::libraries;
use crate::saving;
use crate::store::{self, FileHash, Store};

const MANIFEST: &str = "job.toml";
/// The folder with the scripts, next to the manifest.
const CODE: &str = "code";
/// Whoever compares two jobs with nothing in common does not read more than this.
const MOST_CHANGES: usize = 20;

/// Some names, each with what it stands for.
type Texts = BTreeMap<String, String>;

struct Recipe {
    manifest: Manifest,
    /// The hash of each script, by its path, such as `code/train.py`.
    scripts: Texts,
}

/// What one job has done otherwise than another, in words.
#[derive(Debug, PartialEq, Serialize)]
pub struct Comparison {
    pub title: String,
    pub changes: Vec<String>,
}

/// Where the recipes of a job go: to `results/NAME.recipe`, next to the folder
/// `results/NAME` like its log. If the job goes on with other scripts, there also
/// is `results/NAME.recipe-2`, and so on.
fn places(results: &Path) -> impl Iterator<Item = PathBuf> {
    let name = results.file_name().unwrap_or_default().to_string_lossy();
    let endings = iter::once(String::new()).chain((2..).map(|number: u32| format!("-{number}")));
    endings.map(move |ending| results.with_file_name(format!("{name}.recipe{ending}")))
}

/// The recipes that a job has left so far. It has followed the last one until now.
fn recipes_of(job: &Job) -> Vec<PathBuf> {
    places(&job.results).take_while(|place| place.join(MANIFEST).exists()).collect()
}

/// The folder with the results next to which this manifest is, if it belongs to a
/// recipe.
pub fn results_around(manifest: &Path) -> Option<&Path> {
    let recipe = manifest.parent()?;
    let (_, ending) = recipe.file_name()?.to_str()?.rsplit_once(".recipe")?;
    let is_number = |text: &str| text.parse::<u32>().is_ok();
    let is_recipe = ending.is_empty() || ending.strip_prefix('-').is_some_and(is_number);
    is_recipe.then(|| recipe.parent()).flatten()
}

/// Leaves the recipe of a job that is about to start or to go on with these files.
/// Returns its place, unless the job goes on with what it had before.
pub fn keep(job: &Job, files: &[UnitFile], store: &Store) -> Result<Option<PathBuf>> {
    let recipe = Recipe::of(job, files)?;
    let mut earlier = recipes_of(job);
    // Until its units start, a job only shows those that were done before a stop.
    let has_begun = !job.progress.report().rounds.is_empty();
    if !has_begun {
        // Nothing is left of what was made with these.
        for place in earlier.drain(..) {
            delete(&place)?;
        }
    }
    if let Some(last) = earlier.last()
        && Recipe::read(last).is_ok_and(|before| recipe.goes_on_like(&before))
    {
        recipe.write_manifest(last, &comment_in(&last.join(MANIFEST))?, store)?;
        return Ok(None);
    }

    let place = places(&job.results).nth(earlier.len()).expect("there is always one more number");
    delete(&place)?;
    for file in files {
        if let Some(path) = place_of_script(file) {
            store.copy_out(file, &place.join(path))?;
        }
    }
    let comment = if has_begun { went_on(job, earlier.last()) } else { was_sent(job) };
    recipe.write_manifest(&place, &comment, store)?;
    Ok(Some(place))
}

/// What whoever opens the recipe of a new job reads first.
fn was_sent(job: &Job) -> String {
    let (number, now) = (job.number, Local::now().format("%Y-%m-%d at %H:%M"));
    format!(
        "# What job {number} was made from, on {now}. To do the same again from the\n\
         # beginning, submit this file.\n"
    )
}

/// The same for a job that went on with something else than before.
fn went_on(job: &Job, before: Option<&PathBuf>) -> String {
    let (number, now) = (job.number, Local::now().format("%Y-%m-%d at %H:%M"));
    let start = match job.manifest.has_rounds() {
        true => format!(" from round {}", job.progress.report().rounds_over()),
        false => String::new(),
    };
    let before = before.and_then(|place| place.file_name()).map_or_else(String::new, |name| {
        format!("# Until then it had used {}.\n", name.to_string_lossy())
    });
    format!("# What job {number} went on with{start}, on {now}.\n{before}")
}

/// The lines at the beginning of a manifest that are only for people.
fn comment_in(manifest: &Path) -> Result<String> {
    let text = fs::read_to_string(manifest)?;
    Ok(text.split_inclusive('\n').take_while(|line| line.starts_with('#')).collect())
}

/// Deletes a recipe, and nothing else that someone may have put there.
fn delete(place: &Path) -> Result<()> {
    saving::delete_folder(&place.join(CODE))?;
    let manifest = place.join(MANIFEST);
    if manifest.exists() {
        fs::remove_file(&manifest)
            .with_context(|| format!("cannot delete {}", manifest.display()))?;
    }
    saving::delete_folder_if_empty(place);
    Ok(())
}

/// Where a recipe keeps this file of a job, if it is a script.
fn place_of_script(file: &UnitFile) -> Option<String> {
    Some(format!("{CODE}/{}", file.path.strip_prefix("job/")?))
}

/// A checksum of all that is in each input, whatever the input is called.
fn checksums(manifest: &Manifest, files: &[UnitFile]) -> Result<BTreeMap<String, FileHash>> {
    let checksum = |input: &String| {
        let start = format!("in/{input}/");
        let hash_of = |file: &UnitFile| Some((file.path.strip_prefix(&start)?.into(), file.hash));
        let content: BTreeMap<String, FileHash> = files.iter().filter_map(hash_of).collect();
        Ok((input.clone(), FileHash::of(&serde_json::to_vec(&content)?)))
    };
    manifest.inputs.keys().map(checksum).collect()
}

/// The inputs that are no longer what they were when their recipe was written. No
/// other manifest has checksums.
pub fn changed_inputs(manifest: &Manifest, files: &[UnitFile]) -> Result<Vec<String>> {
    let now = checksums(manifest, files)?;
    let before = manifest.checksums.iter();
    Ok(before
        .filter(|(input, checksum)| now.get(*input) != Some(checksum))
        .map(|(input, _)| input.clone())
        .collect())
}

impl Recipe {
    /// What a job with these files is made from.
    fn of(job: &Job, files: &[UnitFile]) -> Result<Recipe> {
        let mut manifest = job.manifest.clone();
        manifest.job.code = CODE.into();
        manifest.job.versions = libraries::versions(files);
        manifest.checksums = checksums(&manifest, files)?;
        let script = |file: &UnitFile| Some((place_of_script(file)?, file.hash.to_string()));
        Ok(Recipe { manifest, scripts: files.iter().filter_map(script).collect() })
    }

    fn read(place: &Path) -> Result<Recipe> {
        let manifest = Manifest::read(&place.join(MANIFEST))?;
        let script = |(file, path): (PathBuf, String)| {
            let (hash, _) = store::hash_of(&file)?;
            Ok((path, hash.to_string()))
        };
        let scripts = job::find_files(&manifest.job.code, CODE)?.into_iter().map(script);
        Ok(Recipe { scripts: scripts.collect::<Result<_>>()?, manifest })
    }

    fn write_manifest(&self, place: &Path, comment: &str, store: &Store) -> Result<()> {
        let text = format!("{comment}\n{}", toml::to_string(&self.manifest)?);
        let (hash, size) = store.add(text.as_bytes())?;
        store.copy_out(&UnitFile { path: MANIFEST.into(), hash, size }, &place.join(MANIFEST))
    }

    /// Whether what was done with another recipe could have been done with this one.
    /// It could if this one is only for more rounds.
    fn goes_on_like(&self, before: &Recipe) -> bool {
        let fields = differences(&before.fields(), &self.fields());
        fields.iter().all(|(name, ..)| name == "rounds")
            && self.scripts == before.scripts
            && self.data() == before.data()
            && self.libraries() == before.libraries()
            && self.settings() == before.settings()
    }

    /// What the manifest says of the work itself.
    fn fields(&self) -> Texts {
        let manifest = serde_json::to_value(&self.manifest).unwrap_or_default();
        let sections = ["job", "work", "limits", "verify"].into_iter();
        let all = sections.filter_map(|section| manifest[section].as_object()).flatten();
        // The scripts themselves matter, and which libraries were found.
        let is_elsewhere = |name: &str| ["code", "libraries", "versions"].contains(&name);
        all.filter(|(name, _)| !is_elsewhere(name))
            .map(|(name, value)| (name.clone(), in_words(value)))
            .collect()
    }

    fn libraries(&self) -> Texts {
        let versions = self.manifest.job.versions.iter();
        versions.filter_map(|library| library.split_once("==")).map(owned).collect()
    }

    fn settings(&self) -> Texts {
        let settings = self.manifest.settings.iter();
        settings.map(|(name, value)| (name.clone(), value.to_string())).collect()
    }

    fn data(&self) -> Texts {
        let checksums = self.manifest.checksums.iter();
        checksums.map(|(input, hash)| (format!("in/{input}"), hash.to_string())).collect()
    }
}

fn owned((name, value): (&str, &str)) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

/// Writes a field of a manifest as people say it. Lists are like commands.
fn in_words(value: &Json) -> String {
    match value {
        Json::Null => "nothing".into(),
        Json::String(text) => text.clone(),
        Json::Array(all) if all.is_empty() => "nothing".into(),
        Json::Array(all) => all.iter().map(in_words).collect::<Vec<_>>().join(" "),
        other => other.to_string(),
    }
}

/// The names that do not stand for the same thing in both, with what they stand for
/// in each.
fn differences(before: &Texts, after: &Texts) -> Vec<(String, Option<String>, Option<String>)> {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let both = |name: &String| (name.clone(), before.get(name).cloned(), after.get(name).cloned());
    names.into_iter().map(both).filter(|(_, before, after)| before != after).collect()
}

/// What is different in the second recipe, such as `rounds: 10 instead of 5`.
fn changes(before: &Recipe, after: &Recipe) -> Vec<String> {
    let mut changes = Vec::new();
    let values = [
        (before.settings(), after.settings()),
        (before.fields(), after.fields()),
        (before.libraries(), after.libraries()),
    ];
    for (name, before, after) in values.iter().flat_map(|(one, other)| differences(one, other)) {
        let [before, after] = [before, after].map(|value| value.unwrap_or("nothing".into()));
        changes.push(format!("{name}: {after} instead of {before}"));
    }
    let contents = [(&before.scripts, &after.scripts), (&before.data(), &after.data())];
    for (name, before, after) in contents.iter().flat_map(|(one, other)| differences(one, other)) {
        let news = match (before, after) {
            (None, _) => "is new",
            (_, None) => "is gone",
            _ => "has changed",
        };
        changes.push(format!("{name} {news}"));
    }
    changes
}

/// Says what the second job has done otherwise than the first.
pub fn compare(before: &Job, after: &Job) -> Comparison {
    let read = |job: &Job| {
        let last = recipes_of(job).pop();
        Recipe::read(&last.with_context(|| format!("job {} has left no recipe", job.number))?)
    };
    let (one, other) = (before.number, after.number);
    let changes = read(before).and_then(|before| Ok(changes(&before, &read(after)?)));
    let title = match &changes {
        Ok(changes) if changes.is_empty() => {
            format!("Jobs {one} and {other} have the same recipe.")
        }
        Ok(_) => format!("What changes from job {one} to job {other}:"),
        Err(error) => {
            format!("Nobody can say what changes from job {one} to job {other}: {error:#}")
        }
    };
    let mut changes = changes.unwrap_or_default();
    let others = changes.len().saturating_sub(MOST_CHANGES);
    changes.truncate(MOST_CHANGES);
    if others > 0 {
        changes.push(format!("and {others} more"));
    }
    Comparison { title, changes }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::jobs::Options;
    use crate::jobs::tests::TRAINING;
    use crate::progress::UnitState;
    use crate::quantity::Size;
    use crate::round::tests::someone;

    /// The folder where our owner works on a training.
    struct Project {
        folder: TempDir,
        store: Store,
    }

    impl Project {
        fn new() -> Project {
            let folder = tempfile::tempdir().unwrap();
            let store = Store::open(folder.path().join("store"), Size::gigabytes(1)).unwrap();
            let project = Project { folder, store };
            project.write("code/train.py", "train()");
            project.write("code/parts/net.py", "net()");
            project.write("data/a.npy", "a");
            let program = "name = \"job\"\nimage = \"torch\"\ncode = \"code\"\nrun = [\"train\"]";
            let manifest =
                format!("[job]\n{program}\n[inputs]\ndata = \"data\"\n[work]\n{TRAINING}");
            project.write("job.toml", &manifest);
            project
        }

        fn path(&self, name: &str) -> PathBuf {
            self.folder.path().join(name)
        }

        fn write(&self, name: &str, content: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }

        fn edit(&self, name: &str, before: &str, after: &str) {
            self.write(name, &self.read(name).replace(before, after));
        }

        /// A job that starts now, or goes on after some rounds. Its results are in a
        /// folder with its number.
        fn job(&self, number: u32, rounds_done: u32) -> Job {
            let (path, results) = (self.path("job.toml"), self.path(&format!("results/{number}")));
            let manifest = Manifest::read(&path).unwrap();
            let job = Job::new(number, path, manifest, results, Options::default());
            for round in 0..rounds_done {
                job.progress.show_units(round, vec![UnitState::DoneBy(someone(1)); 2]);
            }
            job
        }

        /// Does what the node does with the job, and returns the name of its new recipe.
        fn keep_recipe(&self, job: &Job) -> Option<String> {
            let files = job.manifest.collect_files(&self.store).unwrap();
            let place = keep(job, &files, &self.store).unwrap()?;
            Some(place.file_name().unwrap().to_str().unwrap().to_owned())
        }
    }

    #[test]
    fn a_recipe_does_the_same_again_whatever_has_become_of_the_scripts() {
        let project = Project::new();
        let job = project.job(1, 0);
        let files = job.manifest.collect_files(&project.store).unwrap();
        assert_eq!(project.keep_recipe(&job).unwrap(), "1.recipe");
        project.write("code/train.py", "something else");
        project.write("code/more.py", "even more");

        let again = Manifest::read(&project.path("results/1.recipe/job.toml")).unwrap();
        assert_eq!(again.collect_files(&project.store).unwrap(), files);
        assert_eq!(again.job.run, job.manifest.job.run);
        assert_eq!((again.rounds(), &again.limits), (3, &job.manifest.limits));
        let text = project.read("results/1.recipe/job.toml");
        assert!(text.starts_with("# What job 1 was made from, on 20"), "{text}");
    }

    #[test]
    fn a_recipe_names_the_exact_libraries_that_the_job_has_got() {
        let project = Project::new();
        project.edit("job.toml", "code =", "libraries = [\"timm>=1\"]\ncode =");
        let job = project.job(1, 0);
        let mut files = job.manifest.collect_files(&project.store).unwrap();
        for folder in ["timm-1.0.32", "safetensors-0.8.0"] {
            let path = format!("libraries/python-3/lib/{folder}.dist-info/METADATA");
            files.push(UnitFile { path, ..files[0].clone() });
        }
        keep(&job, &files, &project.store).unwrap();
        let again = Manifest::read(&project.path("results/1.recipe/job.toml")).unwrap();
        assert_eq!(again.job.libraries, ["timm>=1"], "others have to allow only this one");
        assert_eq!(again.job.versions, ["safetensors==0.8.0", "timm==1.0.32"]);
    }

    #[test]
    fn data_that_have_changed_since_the_recipe_was_written_are_noticed() {
        let project = Project::new();
        project.keep_recipe(&project.job(1, 0)).unwrap();
        let changed = || {
            let again = Manifest::read(&project.path("results/1.recipe/job.toml")).unwrap();
            changed_inputs(&again, &again.collect_files(&project.store).unwrap()).unwrap()
        };
        assert!(changed().is_empty());
        project.write("data/b.npy", "b");
        assert_eq!(changed(), ["data"]);
        fs::remove_file(project.path("data/b.npy")).unwrap();
        project.write("data/a.npy", "b");
        assert_eq!(changed(), ["data"]);
        project.write("data/a.npy", "a");
        assert!(changed().is_empty(), "nobody asks for the same dates");
        fs::rename(project.path("data/a.npy"), project.path("data/b.npy")).unwrap();
        assert_eq!(changed(), ["data"], "scripts may look at the names");
    }

    #[test]
    fn a_job_that_goes_on_with_other_scripts_has_one_more_recipe() {
        let project = Project::new();
        project.keep_recipe(&project.job(1, 0)).unwrap();
        assert_eq!(project.keep_recipe(&project.job(1, 1)), None, "nothing has changed");
        project.write("code/train.py", "train(better)");
        assert_eq!(project.keep_recipe(&project.job(1, 2)).unwrap(), "1.recipe-2");
        assert_eq!(project.keep_recipe(&project.job(1, 2)), None);

        assert_eq!(project.read("results/1.recipe/code/train.py"), "train()");
        assert_eq!(project.read("results/1.recipe-2/code/train.py"), "train(better)");
        let text = project.read("results/1.recipe-2/job.toml");
        assert!(text.starts_with("# What job 1 went on with from round 2, on 20"), "{text}");
        assert!(text.contains("\n# Until then it had used 1.recipe.\n"), "{text}");
    }

    #[test]
    fn a_job_that_goes_on_with_other_settings_has_one_more_recipe() {
        let project = Project::new();
        project.keep_recipe(&project.job(1, 0)).unwrap();
        for rate in ["0.1", "0.2"] {
            let mut job = project.job(1, 1);
            job.manifest.job.run = vec!["python".into(), "{rate}".into()];
            job.manifest.settings.insert("rate".into(), rate.into());
            assert!(project.keep_recipe(&job).is_some());
            assert_eq!(project.keep_recipe(&job), None);
        }
    }

    #[test]
    fn a_training_that_only_gets_longer_still_has_one_recipe() {
        let project = Project::new();
        project.keep_recipe(&project.job(1, 0)).unwrap();
        let comment =
            || project.read("results/1.recipe/job.toml").lines().next().unwrap().to_owned();
        let before = comment();
        project.edit("job.toml", "rounds = 3", "rounds = 5");
        assert_eq!(project.keep_recipe(&project.job(1, 3)), None);
        let again = Manifest::read(&project.path("results/1.recipe/job.toml")).unwrap();
        assert_eq!((again.rounds(), comment()), (5, before));
    }

    #[test]
    fn the_recipes_of_an_attempt_that_has_left_nothing_are_replaced() {
        let project = Project::new();
        project.keep_recipe(&project.job(1, 0)).unwrap();
        project.write("code/train.py", "train(better)");
        project.keep_recipe(&project.job(1, 1)).unwrap();
        project.write("results/1.recipe-2/notes.txt", "of our owner");

        fs::remove_file(project.path("code/parts/net.py")).unwrap();
        assert_eq!(project.keep_recipe(&project.job(1, 0)).unwrap(), "1.recipe");
        assert_eq!(project.read("results/1.recipe/code/train.py"), "train(better)");
        assert!(!project.path("results/1.recipe/code/parts").exists());
        assert!(!project.path("results/1.recipe-2/job.toml").exists());
        assert!(project.path("results/1.recipe-2/notes.txt").exists());
    }

    #[test]
    fn what_changes_between_two_jobs_is_said_in_words() {
        let project = Project::new();
        let first = project.job(1, 0);
        project.keep_recipe(&first).unwrap();
        let second = project.job(2, 0);
        project.keep_recipe(&second).unwrap();
        let same = "Jobs 1 and 2 have the same recipe.".to_owned();
        assert_eq!(compare(&first, &second), Comparison { title: same, changes: Vec::new() });

        project.edit("job.toml", "rounds = 3", "rounds = 10\nbest = \"lowest loss\"");
        project.edit("job.toml", "[\"train\"]", "[\"train\", \"--steps\", \"9\"]");
        project.write("code/train.py", "train(better)");
        project.write("code/more.py", "more()");
        fs::remove_file(project.path("code/parts/net.py")).unwrap();
        // The same data in another place are the same data.
        fs::rename(project.path("data"), project.path("pictures")).unwrap();
        project.edit("job.toml", "data = \"data\"", "data = \"pictures\"");
        let third = project.job(3, 0);
        project.keep_recipe(&third).unwrap();
        let Comparison { title, changes } = compare(&second, &third);
        assert_eq!(title, "What changes from job 2 to job 3:");
        let expected = [
            "best: lowest loss instead of nothing",
            "rounds: 10 instead of 3",
            "run: train --steps 9 instead of train",
            "code/more.py is new",
            "code/parts/net.py is gone",
            "code/train.py has changed",
        ];
        assert_eq!(changes, expected);

        project.write("pictures/b.npy", "b");
        let fourth = project.job(4, 0);
        project.keep_recipe(&fourth).unwrap();
        assert_eq!(compare(&third, &fourth).changes, ["in/data has changed"]);
        fs::remove_dir_all(project.path("results/3.recipe")).unwrap();
        let Comparison { title, changes } = compare(&third, &fourth);
        assert!(title.ends_with("from job 3 to job 4: job 3 has left no recipe"), "{title}");
        assert!(changes.is_empty());
    }

    #[test]
    fn jobs_with_nothing_in_common_are_not_compared_in_full() {
        let project = Project::new();
        let (one, other) = (project.job(1, 0), project.job(2, 0));
        project.keep_recipe(&one).unwrap();
        (0..100).for_each(|number| project.write(&format!("code/{number}.py"), ""));
        project.keep_recipe(&other).unwrap();
        let changes = compare(&one, &other).changes;
        assert_eq!((changes.len(), changes.last().unwrap().as_str()), (21, "and 80 more"));
    }

    #[test]
    fn only_the_manifest_of_a_recipe_is_among_the_results_already() {
        for recipe in ["/a/results/unet.recipe/job.toml", "/a/results/unet.v2.recipe-12/job.toml"] {
            assert_eq!(results_around(Path::new(recipe)), Some(Path::new("/a/results")));
        }
        for other in ["/a/job.toml", "/a/unet.recipes/job.toml", "/a/unet.recipe-/job.toml", "/"] {
            assert_eq!(results_around(Path::new(other)), None, "{other}");
        }
    }
}
