//! Moves a job to other machines while it goes on.
//!
//! What it has done stays, and so do its files. Only what is running on a machine that
//! our owner leaves out stops, and begins again on another one. This costs some time. So
//! they should know it before, if the job would then have to wait, or to begin from
//! nothing.

use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Result, ensure};

use crate::candidates;
use crate::jobs::{self, Job};
use crate::net::{NodeId, fingerprint};
use crate::node::Node;

/// Lets only these machines work on a job from now on, or all if there are none. It
/// begins again from nothing only if `start_again` says so. Returns what this changes.
pub async fn move_job(
    node: &Arc<Node>,
    number: u32,
    only_on: BTreeSet<NodeId>,
    start_again: bool,
) -> Result<Vec<String>> {
    let job = node.jobs.find(number)?;
    check_that_it_goes_on(node, &job, &only_on, start_again).await?;
    ensure!(
        !job.has_ended(),
        "job {number} has already ended: {}. To go on with it elsewhere, run \"mulo resume \
         {number} --on MACHINE\"",
        job.describe()
    );

    let mut left_out = job.runs_on();
    left_out.retain(|machine| !jobs::includes(&only_on, *machine));
    let chosen = node.names_of(&only_on);
    let news = match chosen.as_slice() {
        [] => "may run on any machine from now on".into(),
        names => format!("runs only on {} from now on", names.join(" and ")),
    };
    node.jobs.choose_machines(&job, only_on, format!("this job {news}"))?;

    let mut answer = vec![format!("Job {number} {news}.")];
    if !left_out.is_empty() {
        answer.push(format!(
            "What was running on {} begins again on {}, with the same files.",
            node.names_of(&left_out).join(" and "),
            chosen.join(" or ")
        ));
    }
    answer.extend(what_is_given_up(node, &job));
    Ok(answer)
}

/// If the machine that keeps the job is away, says what becomes of all that it may do in
/// the meantime. Nobody knows how much this is.
fn what_is_given_up(node: &Node, job: &Job) -> Option<String> {
    let keeper = node.jobs.keepers.of(job.number)?;
    let is_away = !node.network.connected().contains(&keeper.worker);
    let has_to_come_back = job.only_on() == [keeper.worker].into();
    let (round, name) = (job.progress.report().rounds_over(), node.name_of(keeper.worker));
    (is_away && !has_to_come_back).then(|| {
        format!(
            "It goes on from round {round}. What {name} may have done since then by itself counts \
             only if it is back before another machine begins."
        )
    })
}

/// Fails if a job that is running would have to wait there, or to begin from nothing
/// although our owner has not agreed to this.
async fn check_that_it_goes_on(
    node: &Arc<Node>,
    job: &Job,
    only_on: &BTreeSet<NodeId>,
    start_again: bool,
) -> Result<()> {
    let (number, running) = (job.number, node.dispatcher.machines_of(job));
    let may_stay = |machine: &NodeId| jobs::includes(only_on, *machine);
    if running.is_empty() || running.iter().any(may_stay) {
        return Ok(());
    }
    let chosen: BTreeSet<String> = only_on.iter().copied().map(fingerprint).collect();
    let mut candidates = candidates::for_job(node, job).await?.machines;
    candidates.retain(|machine| chosen.contains(&machine.fingerprint));
    let reasons = candidates.iter().map(|machine| format!("{}: {}.", machine.name, machine.words));
    ensure!(
        candidates.iter().any(|machine| machine.has_time_now),
        "job {number} stays on {}, because elsewhere it would have to wait. {} To let it wait all \
         the same, run \"mulo cancel {number}\" and then \"mulo resume {number} --on MACHINE\"",
        node.names_of(&running).join(" and "),
        reasons.collect::<Vec<_>>().join(" ")
    );
    let has_one_unit = job.manifest.is_whole() && job.manifest.rounds() == 1;
    ensure!(
        start_again || !has_one_unit,
        "job {number} has a single unit, so it would have to begin again from nothing. To agree \
         to this, add \"--start-again\""
    );
    Ok(())
}
