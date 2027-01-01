//! Carries a job without rounds through. Its units do not depend on each other.
//!
//! As long as we are here, `scheduler.rs` hands them out, to several machines at once if it
//! can. If we are away, a machine that keeps the job does one after the other.

use std::sync::Arc;

use anyhow::{Context, Result};

use crate::awaited;
use crate::catching_up::{CatchingUp, News};
use crate::collecting::{self, Collected};
use crate::job::{UnitFile, WorkUnit};
use crate::jobs::Job;
use crate::keepers::Keeper;
use crate::node::Node;
use crate::reporter::Reporter;
use crate::requester::Delivery;
use crate::scheduler::{self, RoundEnd, Scheduler};
use crate::units::{self, Division, Units};

/// Runs the units that are left of a job.
pub async fn run(
    node: &Arc<Node>,
    job: &Arc<Job>,
    files: Vec<UnitFile>,
    division: &Division<'_>,
    scheduler: &mut Scheduler,
) -> Result<()> {
    scheduler.results.check_division(division)?;
    let done = scheduler.results.units_done()?.len() as u32;
    job.tell_what_is_done(done, job.manifest.units_per_round(), "unit");
    let first_files = awaited::fingerprint(&files);
    let (name, mut halfway) = (units::new_name(&job.manifest), None::<Reporter>);
    loop {
        let done_by = scheduler.results.units_done()?;
        let units = Units::new(&job.manifest, &name, 0, files.clone())?;
        let mut catching_up = CatchingUp {
            node,
            job,
            scheduler: &mut *scheduler,
            units: &units,
            done: done_by.len() as u32,
            first_files,
            halfway: &mut halfway,
        };
        match catching_up.ask().await? {
            News::AskAgain => continue,
            News::Rounds(keeper, collected) => {
                take(&mut catching_up, collected, &keeper).await?;
                continue;
            }
            News::Nothing => {}
        }
        match scheduler.run_round(units, &done_by).await? {
            RoundEnd::Done(_) => return Ok(()),
            RoundEnd::AskKeeper(reporter) => halfway = reporter,
        }
    }
}

/// Takes the units that a machine has done without us, if they are good.
async fn take(
    catching_up: &mut CatchingUp<'_>,
    collected: Collected,
    keeper: &Keeper,
) -> Result<()> {
    let (node, job) = (catching_up.node, catching_up.job);
    for (number, opinion) in &collected.rounds {
        let unit = catching_up.units.unit(*number);
        let fault = find_fault(node, job, keeper, &unit, opinion.delivery.clone()).await?;
        if let Some(fault) = fault {
            catching_up.do_without(keeper, &fault)?;
            collected.refuse(fault).await;
            return Ok(());
        }
    }
    for (number, opinion) in &collected.rounds {
        let saved = catching_up.scheduler.results.save(0, *number, opinion);
        saved.with_context(|| catching_up.cannot_save(keeper))?;
        job.progress.tell(format!("{} is done", job.manifest.describe_part(*number)));
    }
    let done = catching_up.scheduler.results.units_done()?;
    job.progress.show_units(0, collecting::states_of_units(job, &done));
    // Only now the machine may forget them.
    let credits = catching_up.scheduler.tally.count_and_pay(keeper.worker, &collected.rounds)?;
    collected.accept(credits).await;
    Ok(())
}

/// Returns what is wrong with a unit that was done without us, if anything is.
async fn find_fault(
    node: &Arc<Node>,
    job: &Job,
    keeper: &Keeper,
    unit: &WorkUnit,
    mut delivery: Delivery,
) -> Result<Option<String>> {
    let fault = scheduler::find_fault(node, job, keeper.worker, unit, &mut delivery).await?;
    Ok(fault.map(|fault| format!("in unit {}, {fault}", unit.unit)))
}
