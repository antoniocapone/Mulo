//! What a job leaves next to its results, to do the same again one day.

use std::fs;
use std::path::PathBuf;

use mulo::commands::Request;
use mulo::jobs;
use mulo::progress::End;

use crate::simulation::{Job, Machine, done_so_far, edit, wait_until};

/// Each round takes a tenth of a second.
const TRAINING: Job = Job {
    run: r#"["measure", "100"]"#,
    work: "kind = \"rounds\"\nrounds = 3\nunits = 2\nstate = \"state.safetensors\"",
    limits: "cpus = 4",
    verify: "",
};

/// The manifest of the recipe of a job, or of a later one.
fn recipe_of(job: &jobs::Job, ending: &str) -> PathBuf {
    let name = job.results.file_name().unwrap().to_str().unwrap();
    job.results.with_file_name(format!("{name}.recipe{ending}")).join("job.toml")
}

fn state_of(job: &jobs::Job) -> Vec<u8> {
    fs::read(job.results.join("state/state.safetensors")).unwrap()
}

#[tokio::test]
async fn a_recipe_makes_the_same_network_even_if_the_job_has_changed_since() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(TRAINING);
    let recipe = recipe_of(&first, "");
    let explanation = format!("its recipe is in {}:", recipe.parent().unwrap().display());
    assert!(laptop.wait_for(first.number).await.unwrap().has_shown(&explanation));

    edit(&first.path, "\"100\"", "\"60\"");
    fs::write(first.path.with_file_name("code/script"), "something else").unwrap();
    let second = laptop.start_from(&first.path).unwrap();
    laptop.wait_for(second.number).await.unwrap();
    assert_ne!(state_of(&second), state_of(&first));

    let again = laptop.start_from(&recipe).unwrap();
    laptop.wait_for(again.number).await.unwrap();
    assert_eq!(state_of(&again), state_of(&first));
    // It is one more attempt, so it goes next to the others.
    assert_eq!(again.results, first.results.with_file_name("job-3"));
}

#[tokio::test]
async fn whoever_compares_two_jobs_sees_what_has_changed_between_them() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(TRAINING);
    laptop.wait_for(first.number).await.unwrap();
    edit(&first.path, "\"100\"", "\"60\"");
    fs::write(first.path.with_file_name("code/script"), "something else").unwrap();
    laptop.start_from(&first.path).unwrap();
    laptop.start_from(&first.path).unwrap();
    laptop.wait_for(2).await.unwrap();
    laptop.wait_for(3).await.unwrap();

    let shown = laptop.command(Request::ShowMetrics { jobs: vec![1, 2, 3] }).await.unwrap();
    let expected = "\nWhat changes from job 1 to job 2:\n  run: measure 60 instead of measure 100\n  \
                    code/script has changed\n\nJobs 2 and 3 have the same recipe.";
    assert!(shown.ends_with(expected), "{shown}");
}

#[tokio::test]
async fn a_training_that_goes_on_with_other_scripts_says_from_when() {
    let laptop = Machine::named("laptop").start().await;
    // With so many rounds, it does not end before it is cancelled.
    let work = TRAINING.work.replace("rounds = 3", "rounds = 6");
    let job = laptop.start_job(Job { work: &work, ..TRAINING });
    wait_until("the first round", || done_so_far(&job) >= 1).await;
    job.cancel();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
    edit(&job.path, "\"100\"", "\"60\"");
    let laptop = laptop.crash_and_start_again().await;
    let round = laptop.resume(job.number).await.unwrap().done_before();

    let [first, second] =
        ["", "-2"].map(|ending| fs::read_to_string(recipe_of(&job, ending)).unwrap());
    assert!(first.contains(r#"run = ["measure", "100"]"#), "{first}");
    assert!(second.contains(r#"run = ["measure", "60"]"#), "{second}");
    assert!(second.contains(&format!("went on with from round {round}, on ")), "{second}");
}

#[tokio::test]
async fn a_recipe_says_so_if_its_data_are_no_longer_the_same() {
    let laptop = Machine::named("laptop").start().await;
    let manifest =
        laptop.write_manifest(Job { verify: "[inputs]\nnumbers = \"data\"", ..TRAINING });
    let data = manifest.with_file_name("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("numbers.csv"), "1, 2").unwrap();
    let warning = "in/numbers has changed since this recipe was written";
    let first = laptop.start_from(&manifest).unwrap();
    assert!(!laptop.wait_for(first.number).await.unwrap().has_shown(warning));

    for (content, has_changed) in [("1, 2", false), ("1, 2, 3", true)] {
        fs::write(data.join("numbers.csv"), content).unwrap();
        let again = laptop.start_from(&recipe_of(&first, "")).unwrap();
        let again = laptop.wait_for(again.number).await.unwrap();
        assert_eq!(again.has_shown(warning), has_changed, "{:?}", again.lines);
    }
}

#[tokio::test]
async fn a_job_does_not_need_its_recipe_to_work() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(TRAINING);
    let results = manifest.with_file_name("results");
    fs::create_dir(&results).unwrap();
    fs::write(results.join("job.recipe"), "not a folder").unwrap();
    let job = laptop.start_from(&manifest).unwrap().number;
    let job = laptop.wait_for(job).await.unwrap();
    assert_eq!(job.times_shown("cannot keep the recipe of this job"), 1, "{:?}", job.lines);
}
