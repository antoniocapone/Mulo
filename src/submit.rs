//! Carries a job through, from its manifest to its results.
//!
//! If the node has stopped in the meantime, only what is left has to be done.
//! `saving.rs` says what that is.

use std::collections::BTreeMap;
use std::slice;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use tokio::sync::mpsc;

use crate::audit::Opinion;
use crate::best;
use crate::dispatcher;
use crate::inputs;
use crate::job::{UnitFile, Work};
use crate::jobs::Job;
use crate::libraries;
use crate::node::Node;
use crate::progress::UnitState;
use crate::quantity::count;
use crate::recipe;
use crate::reduce;
use crate::saving::{BEST, ResultsFolder};
use crate::scheduler::Scheduler;
use crate::store::{Reservation, Store};
use crate::units::{Division, STATE_FOLDER, Units};

/// Runs a job, or what is left of it. Dropping the future stops it.
pub async fn run_job(node: Arc<Node>, job: Arc<Job>) -> Result<()> {
    // What the diary remembers is on show from the beginning.
    let is_new = job.progress.report().rounds.is_empty();
    let results = ResultsFolder::open(&job, node.store.clone(), node.jobs.diary.clone())?;
    // If the job goes on after a stop, it has what it needs from the others.
    if node.jobs.diary.files_of(job.number)?.is_none() {
        inputs::wait_for_others(&node, &job).await?;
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
        Work::Map { .. } => run_units(&job, files, &division, &mut scheduler).await?,
        Work::Rounds { state, .. } => {
            run_rounds(&job, files, state, &node.store, &mut scheduler).await?;
        }
    }
    scheduler.tell_who_helped();
    scheduler.tell_what_units_took();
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
    let mut files = {
        let (node, job) = (node.clone(), job.clone());
        tokio::task::spawn_blocking(move || job.manifest.collect_files(&node.store)).await??
    };
    for input in recipe::changed_inputs(&job.manifest, &files)? {
        job.progress.tell(format!(
            "in/{input} has changed since this recipe was written, so the results may be different"
        ));
    }
    // Getting the libraries takes a while, and other jobs need room too.
    let _kept_so_far = node.store.reserve(&files)?;
    files.extend(get_libraries(node, job).await?);
    let kept = node.store.reserve(&files)?;
    node.jobs.diary.remember_files(job.number, &files)?;
    Ok((files, kept))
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

/// Runs the units that are left of a job without rounds.
async fn run_units(
    job: &Job,
    files: Vec<UnitFile>,
    division: &Division<'_>,
    scheduler: &mut Scheduler,
) -> Result<()> {
    scheduler.results.check_division(division)?;
    let done_by = scheduler.results.units_done()?;
    tell_what_is_done(job, done_by.len() as u32, job.manifest.units_per_round(), "unit");
    let units = Units::new(&job.manifest, &new_name(job), 0, files)?;
    scheduler.run_round(units, &done_by).await?;
    Ok(())
}

/// Runs the rounds that are left, or those that are of use. Each of them starts from the
/// state that the previous one has left, which is the result with this name.
async fn run_rounds(
    job: &Job,
    files: Vec<UnitFile>,
    state_name: &str,
    store: &Store,
    scheduler: &mut Scheduler,
) -> Result<()> {
    let (mut state, inputs): (Vec<UnitFile>, Vec<UnitFile>) =
        files.into_iter().partition(|file| file.path.starts_with(STATE_FOLDER));
    let as_input = |state| UnitFile { path: format!("{STATE_FOLDER}{state_name}"), ..state };
    let mut _state_kept: Reservation;
    let (done, all) = (scheduler.results.rounds_done()?, job.manifest.rounds());
    tell_what_is_done(job, done, all, "round");
    if let Some((last_state, kept)) = scheduler.results.last_state()? {
        // The node may have stopped before it could compare this round with the others.
        let last = done - 1;
        let news = best::compare(job, &scheduler.results, last, &last_state)?;
        if !news.is_empty() {
            job.progress.tell(format!("round {last} was done{news}"));
        }
        state = vec![as_input(last_state)];
        _state_kept = kept;
    }

    let name = new_name(job);
    for round in done..all {
        if let Some(reason) = best::reason_to_end(job, round)? {
            job.progress.tell(reason);
            break;
        }
        scheduler.results.discard_round(round)?;
        let files = [inputs.as_slice(), &state].concat();
        let units = Units::new(&job.manifest, &name, round, files)?;
        let opinions = scheduler.run_round(units, &BTreeMap::new()).await?;
        best::check(job, round).inspect_err(|_| {
            let to_do_again = vec![UnitState::ToDo; opinions.len()];
            job.progress.show_units(round, to_do_again);
        })?;
        let average = average_states(&opinions, state_name, store)?;
        scheduler.results.save_round(round, &opinions, &average)?;
        _state_kept = store.reserve(slice::from_ref(&average))?;
        let news = best::compare(job, &scheduler.results, round, &average)?;
        state = vec![as_input(average)];
        let left = all - round - 1;
        scheduler.count_round(left);
        let time = job.time_left().map_or_else(String::new, |time| format!(" in {time}"));
        job.progress.tell(format!("round {round} is done, {left} to go{time}{news}"));
    }
    Ok(())
}

fn tell_what_is_done(job: &Job, done: u32, all: u32, thing: &str) {
    if done > 0 {
        job.progress.tell(format!("going on: {done} of {} done", count(all, thing)));
    }
}

/// What the other machines call the job. This changes whenever the job goes on,
/// so that two receipts for the same unit do not look like copies.
fn new_name(job: &Job) -> String {
    format!("{}-{:08x}", job.manifest.job.name, rand::random::<u32>())
}

/// Combines the states that the units of a round have arrived at into the one
/// that the next round starts from.
fn average_states(opinions: &[Opinion], name: &str, store: &Store) -> Result<UnitFile> {
    let states: Vec<&UnitFile> =
        opinions.iter().filter_map(|opinion| opinion.delivery.find(name)).collect();
    ensure!(states.len() == opinions.len(), "some units have not left their state, {name}");
    if let [only] = states.as_slice() {
        return Ok(UnitFile::clone(only));
    }
    let contents = states.iter().map(|state| store.read(state.hash));
    let average = reduce::average(&contents.collect::<Result<Vec<_>>>()?)?;
    let (hash, size) = store.add(average.as_slice())?;
    Ok(UnitFile { path: name.to_owned(), hash, size })
}
