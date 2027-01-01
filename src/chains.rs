//! Leaves a job that waits for another one with the machine that does the other.
//!
//! Our owner may send a whole chain of jobs, where each needs what the one before it
//! leaves, and then switch this machine off. If another machine keeps the first of them, it
//! can do the rest too. So it gets the scripts and inputs that are there already, and hears
//! from which job it has to take the others. `awaited.rs` says how it finds them.
//!
//! When we are back, the job in front has to end well here first. What comes after it only
//! counts if that machine has begun it with the same files that we would use now.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::time::{Instant, sleep};

use crate::awaited::{AwaitedInput, is_there_in_the_end};
use crate::entrusting;
use crate::errands::Instructions;
use crate::job::{UnitFile, WorkUnit};
use crate::jobs::Job;
use crate::libraries::is_library;
use crate::net::{self, NodeId};
use crate::node::Node;
use crate::quantity::Alone;
use crate::submit;
use crate::units::{self, Units};

/// The job in front may move to another machine, or start again under another name.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(1);
/// If the machine cannot take the job now, it may have room for it later.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_secs(60);

/// Where a job can go on after those that it waits for, and what it takes from them there.
#[derive(Clone, PartialEq)]
struct Place {
    worker: NodeId,
    awaited: Vec<AwaitedInput>,
}

/// The unit of a job with the files that are there already, without these inputs.
struct Prepared {
    without: BTreeSet<String>,
    unit: WorkUnit,
}

/// Keeps a job that waits for others with the machine that does them, until this is
/// dropped.
pub async fn leave_behind_the_others(node: &Arc<Node>, job: &Arc<Job>) {
    let keepers = &node.jobs.keepers;
    let (mut left_in, mut prepared, mut problem) = (None, None, None);
    loop {
        let now = Instant::now();
        match place_of(node, job) {
            None => keepers.has_stopped(job.number),
            // It cannot have begun there, because the others are not done.
            Some(place) if left_in.as_ref() == Some(&place) => {
                keepers.is_known(job.number, now);
                keepers.is_ready(job.number);
            }
            Some(place) => {
                let result = leave(node, job, &place, &mut prepared).await;
                left_in = result.is_ok().then_some(place.clone());
                if let Err(error) = result {
                    let reason = entrusting::reason_in_words(&error);
                    if reason.is_some() && reason != problem {
                        entrusting::explain(node, job, place.worker, reason.as_deref());
                        problem = reason;
                    }
                    if !net::is_out_of_reach(&error) {
                        sleep(TIME_TO_TRY_AGAIN).await;
                    }
                }
            }
        }
        sleep(TIME_BETWEEN_LOOKS).await;
    }
}

/// Finds the machine that keeps all the jobs that this one waits for. Returns nothing if
/// they are not in the same place, or if this job cannot go on there without us.
fn place_of(node: &Node, job: &Job) -> Option<Place> {
    let (keepers, network) = (&node.jobs.keepers, &node.network);
    let (mut workers, mut made_by) = (BTreeSet::new(), BTreeMap::new());
    for number in &job.waits_for {
        let other = node.jobs.find(*number).ok()?;
        if !other.has_ended() {
            let keeper = keepers.of(*number).filter(|keeper| keeper.is_ready)?;
            // It may have done more than we know, and then we hear about it first.
            if keepers.ahead_with(*number, network).is_some() {
                return None;
            }
            workers.insert(keeper.worker);
            made_by.insert(keeper.name, other);
        }
    }
    let worker = workers.pop_first().filter(|_| workers.is_empty())?;
    let can_go_on = network.connected().contains(&worker)
        && matches!(network.time_alone_on(worker), Some(Alone::For(_)))
        && job.may_run_on(worker);
    // Several machines would share each round, and a single one cannot do that.
    let is_split = job.manifest.has_rounds() && !job.manifest.is_whole();
    if !can_go_on || is_split {
        return None;
    }
    let mut awaited = Vec::new();
    for (input, path) in &job.manifest.inputs {
        let maker = made_by.iter().find(|(_, other)| path.starts_with(&other.results));
        let Some((name, other)) = maker else { continue };
        let wanted = path.strip_prefix(&other.results).ok()?.to_str()?.to_owned();
        if !is_there_in_the_end(&wanted, &other.manifest) {
            return None;
        }
        awaited.push(AwaitedInput { input: input.clone(), made_by: name.clone(), wanted });
    }
    Some(Place { worker, awaited })
}

/// Leaves a job in this place, with all that is there already.
async fn leave(
    node: &Arc<Node>,
    job: &Arc<Job>,
    place: &Place,
    prepared: &mut Option<Prepared>,
) -> Result<()> {
    let inputs: BTreeSet<String> =
        place.awaited.iter().map(|awaited| awaited.input.clone()).collect();
    let can_be_used = match prepared {
        Some(Prepared { without, unit }) => {
            *without == inputs && node.store.find_missing(&unit.files).await?.is_empty()
        }
        None => false,
    };
    if !can_be_used {
        *prepared = None;
    }
    let unit = match prepared {
        Some(prepared) => prepared.unit.clone(),
        None => {
            let unit = prepare(node, job, &inputs).await?;
            prepared.insert(Prepared { without: inputs, unit }).unit.clone()
        }
    };
    let errand = Instructions { awaited: place.awaited.clone(), ..Instructions::of(job, None) };
    // With a new name, it takes the place of what may be there from before.
    let name = units::new_name(&job.manifest);
    let unit = WorkUnit { job: name, errand: Some(errand), ..unit };
    let _kept = node.store.reserve(&unit.files)?;
    let keepers = &node.jobs.keepers;
    keepers.entrust_before_its_time(job.number, place.worker, &unit.job)?;
    match entrusting::leave(node.clone(), place.worker, unit).await {
        Ok(()) => keepers.is_ready(job.number),
        Err(error) => {
            keepers.dismiss(job.number)?;
            return Err(error);
        }
    }
    Ok(())
}

/// Collects all files of a job, except for these inputs.
async fn prepare(node: &Arc<Node>, job: &Arc<Job>, inputs: &BTreeSet<String>) -> Result<WorkUnit> {
    let manifest = job.manifest.without(inputs);
    let files = submit::collect_files(node, job, manifest.clone()).await?;
    let libraries: Vec<UnitFile> = files.iter().filter(|file| is_library(file)).cloned().collect();
    node.jobs.diary.remember_libraries(job.number, &libraries)?;
    Ok(Units::new(&manifest, &job.manifest.job.name, 0, files)?.unit(0))
}

/// Decides whether what a machine may have done of a job still matters, now that those in
/// front of it are done.
pub fn check_keeper(node: &Node, job: &Job) -> Result<()> {
    let keepers = &node.jobs.keepers;
    let Some(keeper) = keepers.of(job.number).filter(|keeper| keeper.makes_inputs) else {
        return Ok(());
    };
    let mut has_made_them = true;
    for number in &job.waits_for {
        let done = node.jobs.diary.units_done(*number)?;
        let last = done.last().into_iter().flat_map(|units| units.values());
        has_made_them &= last.into_iter().all(|worker| *worker == keeper.worker);
    }
    // Otherwise it cannot have begun, or has used what we do not want.
    if has_made_them && keepers.ahead_with(job.number, &node.network).is_some() {
        return Ok(());
    }
    keepers.dismiss(job.number)
}
