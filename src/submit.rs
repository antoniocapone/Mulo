//! Carries a job through, from its manifest to its results.
//!
//! If the node has stopped in the meantime, only what is left has to be done.
//! `saving.rs` says what that is.

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use crate::chains;
use crate::dispatcher;
use crate::inputs;
use crate::job::{Manifest, UnitFile, Work};
use crate::jobs::Job;
use crate::libraries;
use crate::mapping;
use crate::node::Node;
use crate::quantity::count;
use crate::recipe;
use crate::saving::{BEST, ResultsFolder};
use crate::scheduler::Scheduler;
use crate::store::Reservation;
use crate::training;
use crate::units::Division;

/// Runs a job, or what is left of it. Dropping the future stops it.
pub async fn run_job(node: Arc<Node>, job: Arc<Job>) -> Result<()> {
    // What the diary remembers is on show from the beginning.
    let is_new = job.progress.report().rounds.is_empty();
    let results = ResultsFolder::open(&job, node.store.clone(), node.jobs.diary.clone())?;
    // If the job goes on after a stop, it has what it needs from the others.
    if node.jobs.diary.files_of(job.number)?.is_none() {
        tokio::select! {
            result = inputs::wait_for_others(&node, &job) => result?,
            () = chains::leave_behind_the_others(&node, &job) => {}
        }
        chains::check_keeper(&node, &job)?;
    }
    let started = Instant::now();
    let (files, _kept) = find_files(&node, &job).await?;
    keep_recipe(&node, &job, &files).await?;
    let division = Division::of(&job.manifest, files.iter().map(|file| file.path.as_str()))?;
    if let Some(line) = division.describe() {
        job.progress.tell(line);
    }

    if job.manifest.is_whole() {
        dispatcher::wait_for_earlier_jobs(&node, &job).await;
    }
    let mut scheduler = Scheduler::new(node.clone(), job.clone(), results);
    match &job.manifest.work {
        Work::Map { .. } => mapping::run(&node, &job, files, &division, &mut scheduler).await?,
        Work::Rounds { state, .. } => {
            training::run(node.clone(), job.clone(), files, state, &mut scheduler).await?;
        }
    }
    scheduler.tally.tell_who_helped();
    scheduler.tally.tell_what_units_took();
    // The job cannot tell anything while someone looks at its report.
    let best = job.progress.report().best.clone();
    if let Some(best) = best {
        let place = job.results.join(BEST);
        job.progress.tell(format!("the best is {best}: its state is in {}", place.display()));
    }
    job.progress.tell(format!(
        "{} in {}: the results are in {}",
        if is_new { "done" } else { "the rest was done" },
        count(started.elapsed().as_secs(), "second"),
        job.results.display()
    ));
    Ok(())
}

/// Finds the scripts, inputs and libraries of a job, and protects them in the
/// store. A job that goes on after a stop uses those that it had before, even if
/// its owner has changed them in the meantime.
async fn find_files(node: &Arc<Node>, job: &Arc<Job>) -> Result<(Vec<UnitFile>, Reservation)> {
    if let Some(files) = node.jobs.diary.files_of(job.number)? {
        let kept = node.store.reserve(&files)?;
        if node.store.find_missing(&files).await?.is_empty() {
            return Ok((files, kept));
        }
        job.progress.tell(
            "some files of this job are lost or damaged in the store: reading them again".into(),
        );
    }
    let files = collect_files(node, job, job.manifest.clone()).await?;
    for input in recipe::changed_inputs(&job.manifest, &files)? {
        job.progress.tell(format!(
            "in/{input} has changed since this recipe was written, so the results may be different"
        ));
    }
    let kept = node.store.reserve(&files)?;
    node.jobs.diary.remember_files(job.number, &files)?;
    Ok((files, kept))
}

/// Brings into the store all files that this manifest of a job asks for.
pub async fn collect_files(
    node: &Arc<Node>,
    job: &Job,
    manifest: Manifest,
) -> Result<Vec<UnitFile>> {
    let store = node.store.clone();
    let mut files = tokio::task::spawn_blocking(move || manifest.collect_files(&store)).await??;
    // Getting the libraries takes a while, and other jobs need room too.
    let _kept_so_far = node.store.reserve(&files)?;
    files.extend(get_libraries(node, job).await?);
    Ok(files)
}

/// Leaves the recipe of a job next to its results. If this cannot be done, the job
/// does without.
async fn keep_recipe(node: &Arc<Node>, job: &Arc<Job>, files: &[UnitFile]) -> Result<()> {
    let keep = {
        let (node, job, files) = (node.clone(), job.clone(), files.to_vec());
        move || recipe::keep(&job, &files, &node.store)
    };
    match tokio::task::spawn_blocking(keep).await? {
        Ok(None) => {}
        Ok(Some(place)) => job.progress.tell(format!(
            "its recipe is in {}: submit the manifest that is there to do the same again",
            place.display()
        )),
        Err(error) => job.progress.tell(format!("cannot keep the recipe of this job: {error:#}")),
    }
    Ok(())
}

/// Gets the libraries that the manifest asks for, with those that they need.
async fn get_libraries(node: &Node, job: &Job) -> Result<Vec<UnitFile>> {
    let program = &job.manifest.job;
    if program.libraries.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(files) = node.jobs.diary.libraries_of(job.number)?
        && node.store.find_missing(&files).await?.is_empty()
    {
        return Ok(files);
    }
    job.progress.tell(format!("getting the libraries {}", program.libraries.join(" and ")));
    let (output, mut lines) = mpsc::channel(100);
    let show_lines = async {
        while let Some(line) = lines.recv().await {
            job.progress.tell(line);
        }
    };
    let get = node.runner.get_libraries(program, output);
    let (files, ()) = tokio::join!(get, show_lines);
    let files = files.context("cannot get the libraries of this job")?;

    job.progress.tell(match libraries::versions(&files).as_slice() {
        [] => format!("the image \"{}\" has all of them already", program.image),
        versions => format!("this job brings {}", versions.join(", ")),
    });
    Ok(files)
}
