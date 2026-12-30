//! What happens to the results when our owner sends the same job again.

use std::fs;
use std::path::Path;

use mulo::commands::{Request, Submission};
use mulo::progress::End;

use crate::simulation::{Job, Machine, SimulatedNode, done_so_far, wait_until};

/// The units run one at a time, for a tenth of a second each.
const JOB: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 3",
    limits: "cpus = 4",
    verify: "",
};

/// Sends a job that saves its results in this folder. Returns the reason if it
/// is refused.
async fn send(laptop: &SimulatedNode, manifest: &Path, folder: &Path) -> Result<String, String> {
    let (manifests, results) = (vec![manifest.into()], Some(folder.into()));
    let submission = Submission { manifests, results, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await
}

#[tokio::test]
async fn every_attempt_has_a_folder_of_its_own() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(JOB);
    // Nobody has to wait until it ends, nor to rename anything.
    let others = [(); 2].map(|()| laptop.start_from(&first.path).unwrap());
    let folders = [&first, &others[0], &others[1]].map(|job| job.results.file_name().unwrap());
    assert_eq!(folders, ["job", "job-2", "job-3"]);
    for job in [first, others[0].clone(), others[1].clone()] {
        laptop.wait_for(job.number).await.unwrap();
        for unit in 0..3 {
            assert!(job.results.join(format!("unit-{unit}/state.safetensors")).exists());
        }
    }
}

#[tokio::test]
async fn our_owner_knows_where_the_results_of_a_new_attempt_are() {
    let laptop = Machine::named("laptop").start().await;
    let first = laptop.start_job(JOB);
    let first_lines = laptop.wait_for(first.number).await.unwrap().lines;
    assert!(!first_lines.iter().any(|line| line.contains("already there")), "{first_lines:?}");

    let second = laptop.start_from(&first.path).unwrap();
    let (usual, folder) = (first.results.display(), second.results.display());
    let explanation = format!("{usual} is already there, so the results go to {folder}");
    let second_lines = laptop.wait_for(second.number).await.unwrap().lines;
    assert_eq!(second_lines[0], explanation);
    // The first is done, so there is nothing to go on with.
    assert!(!second_lines.iter().any(|line| line.contains("mulo resume")), "{second_lines:?}");
    let log = fs::read_to_string(format!("{folder}.log")).unwrap();
    assert!(log.lines().nth(1).unwrap().ends_with(&explanation), "{log}");
}

#[tokio::test]
async fn whoever_starts_again_by_mistake_hears_how_to_go_on() {
    let laptop = Machine::named("laptop").start().await;
    // With so many units, it does not end before it is cancelled.
    let first = laptop.start_job(Job { work: "kind = \"map\"\nunits = 6", ..JOB });
    wait_until("the first result", || done_so_far(&first) >= 1).await;
    first.cancel();
    assert_eq!(first.progress.wait_for_the_end().await, End::Cancelled);

    let second = laptop.start_from(&first.path).unwrap();
    let advice = "to go on with job 1 instead of starting again, run \"mulo cancel 2\" and then \
                  \"mulo resume 1\"";
    assert_eq!(second.progress.report().lines.iter().nth(1).unwrap(), advice);
    laptop.command(Request::Cancel { job: 2 }).await.unwrap();
    assert!(laptop.resume(1).await.unwrap().done_before() >= 1);
}

#[tokio::test]
async fn attempts_are_compared_by_what_they_have_arrived_at() {
    let laptop = Machine::named("laptop").start().await;
    let measure = Job { run: r#"["measure", "50"]"#, ..JOB };
    let training = "kind = \"rounds\"\nrounds = 2\nunits = 2\nstate = \"state.safetensors\"";
    for job in [JOB, measure, Job { work: training, ..measure }] {
        laptop.submit(job).await.unwrap();
    }
    let compare = async |jobs: &[u32]| {
        let shown = laptop.command(Request::ShowMetrics { jobs: jobs.into() }).await?;
        let words = shown.lines().map(|line| line.split_whitespace().map(String::from).collect());
        Ok::<Vec<Vec<String>>, String>(words.collect())
    };
    let table = compare(&[2, 3]).await.unwrap();
    assert_eq!(table[0], ["job", "round", "unit", "loss"]);
    let places = table[1..6].iter().map(|line| line[..line.len() - 1].join(" "));
    assert_eq!(places.collect::<Vec<_>>(), ["2 0", "2 1", "2 2", "3 1 0", "3 1 1"]);
    assert!(table[7].join(" ").starts_with("Of a training, this is the best round"), "{table:?}");
    // Nobody has to explain rounds to those who have none.
    assert_eq!(compare(&[2, 2]).await.unwrap().len(), 7);

    let error = compare(&[1, 2]).await.unwrap_err();
    assert!(error.contains("job 1 has left no metrics yet"), "{error}");
    let error = compare(&[2, 9]).await.unwrap_err();
    assert!(error.contains("there is no job 9"), "{error}");
}

/// Whoever wants to start from the beginning may well delete the folder first.
#[tokio::test]
async fn a_job_that_is_running_keeps_its_folder_even_if_someone_deletes_it() {
    let laptop = Machine::named("laptop").start().await;
    // With so many units, it does not end before it is cancelled.
    let first = laptop.start_job(Job { work: "kind = \"map\"\nunits = 100", ..JOB });
    wait_until("the first result", || done_so_far(&first) >= 1).await;
    fs::remove_dir_all(&first.results).unwrap();
    let second = laptop.start_from(&first.path).unwrap();
    assert_eq!(second.results, first.results.with_file_name("job-2"));
    let error = send(&laptop, &first.path, &first.results).await.unwrap_err();
    assert!(error.contains("job 1 is still running"), "{error}");
    assert!(error.contains("run \"mulo cancel 1\""), "{error}");

    first.cancel();
    first.progress.wait_for_the_end().await;
    let _ = fs::remove_dir_all(&first.results);
    send(&laptop, &first.path, &first.results).await.unwrap();
}

#[tokio::test]
async fn a_folder_that_our_owner_has_chosen_is_never_replaced_by_another() {
    let laptop = Machine::named("laptop").start().await;
    let manifest = laptop.write_manifest(JOB);
    let folder = manifest.with_file_name("my results");
    send(&laptop, &manifest, &folder).await.unwrap();
    laptop.wait_for(1).await.unwrap();
    assert!(folder.join("unit-2").exists());

    let error = send(&laptop, &manifest, &folder).await.unwrap_err();
    assert!(error.contains("already exists: delete it, or choose another folder"), "{error}");
    assert!(error.contains("To go on with job 1 instead"), "{error}");
    fs::create_dir(folder.with_file_name("empty")).unwrap();
    let error = send(&laptop, &manifest, &folder.with_file_name("empty")).await.unwrap_err();
    assert!(error.ends_with("choose another folder"), "{error}");
}
