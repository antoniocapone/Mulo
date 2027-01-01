//! Tells our owner what becomes of their jobs if they switch this machine off.
//!
//! A whole job that runs on another machine goes on there by itself, and one that waits for
//! its turn there begins by itself, even if it needs what the first one makes. All the others stop, and go on when this machine is
//! back.

use std::collections::BTreeMap;

use tokio::time::Instant;

use crate::jobs::Job;
use crate::net::NodeId;
use crate::node::Node;
use crate::quantity::{Alone, TimeSpan};

/// What to expect, unless all jobs would stop, or there are none.
pub fn what_to_expect(node: &Node) -> Option<String> {
    let mut go_on: BTreeMap<NodeId, Vec<u32>> = BTreeMap::new();
    let (mut stop, mut warnings) = (Vec::new(), String::new());
    for job in node.jobs.list().iter().filter(|job| !job.has_ended()) {
        match who_goes_on_with(node, job) {
            Some((worker, limit)) => {
                go_on.entry(worker).or_default().push(job.number);
                if takes_longer_than(limit, node, job) {
                    let (name, number) = (node.name_of(worker), job.number);
                    warnings +=
                        &format!(" But {name} stops after {limit}, and job {number} needs longer.");
                }
            }
            None => stop.push(job.number),
        }
    }
    let go_on: Vec<_> = go_on.iter().map(|(who, jobs)| (node.name_of(*who), jobs)).collect();
    describe(&go_on, &stop).map(|what| what + &warnings)
}

/// Whether a job gets to its end even if this machine falls asleep now, as far as we know.
pub fn can_do_without_us(node: &Node, job: &Job) -> bool {
    let keeper = who_goes_on_with(node, job);
    keeper.is_some_and(|(_, limit)| !takes_longer_than(limit, node, job))
}

/// The machine that would go on with a job, and for how long. It has to be here, and to
/// have all the files.
fn who_goes_on_with(node: &Node, job: &Job) -> Option<(NodeId, TimeSpan)> {
    let keeper = node.jobs.keepers.of(job.number).filter(|keeper| keeper.is_ready)?;
    match node.network.time_alone_on(keeper.worker)? {
        Alone::For(limit) => Some((keeper.worker, limit)),
        Alone::Never => None,
    }
}

/// Whether what is left of a job takes longer than this, as far as we know.
fn takes_longer_than(limit: TimeSpan, node: &Node, job: &Job) -> bool {
    let limit = limit.as_duration();
    match job.progress.report().expected_end {
        Some(end) => end > Instant::now() + limit,
        // It may have to wait for others that come first.
        None => {
            let seconds = node.dispatcher.seconds_left(job.number);
            seconds.is_some_and(|seconds| seconds > limit.as_secs_f64())
        }
    }
}

fn describe(go_on: &[(String, &Vec<u32>)], stop: &[u32]) -> Option<String> {
    let ((first, theirs), others) = go_on.split_first()?;
    let others = others.iter().map(|(name, jobs)| format!(", and {name} with {}", words_for(jobs)));
    let who = format!("{first} goes on with {} by itself", words_for(theirs));
    let who = [who].into_iter().chain(others).collect::<String>();
    Some(match stop {
        [] => format!("You can switch this machine off: {who}."),
        [one] => {
            format!("If you switch this machine off, {who}. Job {one} waits until it is back.")
        }
        many => format!(
            "If you switch this machine off, {who}. The other {} wait until it is back.",
            many.len()
        ),
    })
}

/// As in `jobs 3, 4 and 7`.
fn words_for(jobs: &[u32]) -> String {
    let numbers: Vec<String> = jobs.iter().map(u32::to_string).collect();
    match numbers.as_slice() {
        [all @ .., last] if !all.is_empty() => format!("jobs {} and {last}", all.join(", ")),
        numbers => format!("job {}", numbers.concat()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_owner_knows_which_jobs_go_on_without_this_machine() {
        let say = |go_on: &[(&str, &[u32])], stop: &[u32]| {
            let go_on: Vec<_> =
                go_on.iter().map(|(name, jobs)| (name.to_string(), jobs.to_vec())).collect();
            let go_on: Vec<_> = go_on.iter().map(|(name, jobs)| (name.clone(), jobs)).collect();
            describe(&go_on, stop).unwrap_or_default()
        };
        assert_eq!(say(&[], &[]), "");
        assert_eq!(say(&[], &[3]), "");
        assert_eq!(
            say(&[("pc", &[12])], &[]),
            "You can switch this machine off: pc goes on with job 12 by itself."
        );
        assert_eq!(
            say(&[("pc", &[12, 13, 15]), ("tablet", &[14])], &[]),
            "You can switch this machine off: pc goes on with jobs 12, 13 and 15 by itself, and \
             tablet with job 14."
        );
        assert_eq!(
            say(&[("pc", &[12])], &[13]),
            "If you switch this machine off, pc goes on with job 12 by itself. Job 13 waits until \
             it is back."
        );
        assert_eq!(
            say(&[("pc", &[12])], &[13, 14, 15]),
            "If you switch this machine off, pc goes on with job 12 by itself. The other 3 wait \
             until it is back."
        );
    }
}
