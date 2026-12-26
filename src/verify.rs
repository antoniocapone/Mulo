//! How the requester makes sure that other machines did what they say.
//!
//! There are two ways. Some units are repeated by a second machine, and
//! `audit.rs` keeps track of those. Besides, the author of a job can write a
//! program that checks every result.

use std::sync::Arc;

use anyhow::{Result, bail};

use crate::job::{Needs, UnitFile, WorkUnit};
use crate::node::Node;
use crate::requester::{self, Answer, Delivery, Failure};

/// How likely it is that a unit is repeated by a second machine.
///
/// It depends on how many results of the worker have been confirmed so far.
/// The first is always repeated, then fewer and fewer: about 22 of the first
/// 100, and 75 of the first 1000. The author of the job can ask for more.
pub fn chance_of_repeating(confirmed: u32, at_least: f64) -> f64 {
    (3.0 / (3.0 + f64::from(confirmed))).max(at_least)
}

/// Runs the job's own check on a result, on this machine. Returns what is wrong
/// with the result, if anything is.
pub async fn find_fault(
    node: &Arc<Node>,
    check: &[String],
    unit: &WorkUnit,
    delivery: &Delivery,
) -> Result<Option<String>> {
    let limits = node.queue.reduced_to_fit(&unit.needs.limits);
    let needs = Needs { limits, ..unit.needs.clone() };
    let results = delivery.results.iter().map(|file| {
        let path = format!("in/result/{}", file.path);
        UnitFile { path, ..file.clone() }
    });
    let files = unit.files.iter().cloned().chain(results).collect();
    let unit = WorkUnit { run: check.to_vec(), needs, files, ..unit.clone() };

    let conversation = node.talk_to(node.id).await?;
    let mut turn = match requester::ask_for_turn(node.id, conversation, &unit.needs).await? {
        Answer::Granted(turn) => turn,
        Answer::Refused(reason) => bail!("this machine cannot run the job's check: {reason}"),
    };
    match turn.run(&unit, &node.store, |_| {}).await {
        Ok(_) => Ok(None),
        Err(Failure::Unit(reason)) => Ok(Some(reason)),
        Err(Failure::Worker(error)) => Err(error.context("cannot run the job's check")),
        // Nobody takes a machine back from its own owner, and the files are here.
        Err(Failure::TakenBack | Failure::NoRoom) => bail!("the job's check was stopped"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_is_checked_less_and_less_as_its_results_are_confirmed() {
        assert_eq!(chance_of_repeating(0, 0.0), 1.0);
        assert_eq!(chance_of_repeating(3, 0.0), 0.5);
        assert!(chance_of_repeating(1000, 0.0) < 0.01);
        assert_eq!(chance_of_repeating(1000, 0.2), 0.2);
    }
}
