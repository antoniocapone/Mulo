//! The machines that may work on a job: which ones to ask for a turn, and which
//! ones to leave out.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::job::Needs;
use crate::jobs::Job;
use crate::net::NodeId;
use crate::node::Node;
use crate::requester::{self, Answer, GrantedTurn};
use crate::runner::MachineInfo;

/// A worker that fails this many times in a row gets no more units of the job.
const MOST_FAILURES: u32 = 2;
/// A worker that refuses is asked again after this time. Its owner may lend
/// more by then, or the hours in which it lends may have begun.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(60);

pub struct Team {
    node: Arc<Node>,
    job: Arc<Job>,
    members: BTreeMap<NodeId, Member>,
    /// Those that gave a wrong result. They get nothing more from this job.
    liars: BTreeSet<NodeId>,
    /// The answers that we are waiting for, after asking for a turn.
    answers: JoinSet<(NodeId, Result<Answer>)>,
    /// Reports when nodes arrive or leave.
    changes: watch::Receiver<()>,
}

#[derive(Default)]
struct Member {
    /// We are waiting for this worker to give us a turn.
    asked: bool,
    /// Known once it has given us the first turn.
    machine: Option<MachineInfo>,
    /// How many times in a row it has failed.
    failures: u32,
    /// Why it gets no units, if so.
    problem: Option<Problem>,
}

struct Problem {
    reason: String,
    /// If this is missing, the worker has to leave and come back.
    ask_again: Option<Instant>,
}

impl Team {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Team {
        Team {
            job,
            members: BTreeMap::new(),
            liars: BTreeSet::new(),
            answers: JoinSet::new(),
            changes: node.network.changes(),
            node,
        }
    }

    /// Asks for a turn every worker that `can_help`, unless it has not answered
    /// yet. We know nothing about its machine until it gives us the first turn.
    pub fn ask_for_turns(
        &mut self,
        needs: &Needs,
        can_help: impl Fn(NodeId, Option<&MachineInfo>) -> bool,
    ) {
        let mut present = self.node.workers();
        present.retain(|worker| self.job.may_run_on(*worker));
        // Whoever leaves and comes back later starts afresh.
        self.members.retain(|worker, member| member.asked || present.contains(worker));
        for worker in present {
            let member = self.members.entry(worker).or_default();
            let is_welcome = member.is_welcome() && !self.liars.contains(&worker);
            if member.asked || !is_welcome || !can_help(worker, member.machine.as_ref()) {
                continue;
            }
            member.asked = true;
            let (node, needs) = (self.node.clone(), needs.clone());
            self.answers.spawn(async move {
                let answer = match node.talk_to(worker).await {
                    Ok(talk) => requester::ask_for_turn(worker, talk, &needs).await,
                    Err(error) => Err(error),
                };
                (worker, answer)
            });
        }
    }

    /// Waits until a worker gives us a turn. Returns nothing if something else
    /// happens that makes it worth asking again.
    pub async fn wait_for_turn(&mut self) -> Result<Option<GrantedTurn>> {
        let now = Instant::now();
        let problems = self.members.values().filter_map(|member| member.problem.as_ref());
        let times = problems.filter_map(|problem| problem.ask_again).filter(|time| *time > now);
        let ask_again = times.min();
        tokio::select! {
            Some(answer) = self.answers.join_next() => {
                let (worker, answer) = answer?;
                Ok(self.handle_answer(worker, answer))
            }
            Ok(()) = self.changes.changed() => Ok(None),
            () = tokio::time::sleep_until(ask_again.unwrap_or(now)), if ask_again.is_some() => {
                Ok(None)
            }
        }
    }

    fn handle_answer(&mut self, worker: NodeId, answer: Result<Answer>) -> Option<GrantedTurn> {
        let member = self.members.entry(worker).or_default();
        member.asked = false;
        // Something may have gone wrong there since we asked for this turn, which
        // must not bring it back.
        if !member.is_welcome() {
            return None;
        }
        match answer {
            Ok(Answer::Granted(turn)) => {
                member.machine = Some(turn.machine.clone());
                member.problem = None;
                return Some(turn);
            }
            Ok(Answer::Refused(reason)) => {
                self.leave_out(worker, reason, Some(Instant::now() + TIME_TO_ASK_AGAIN));
            }
            Err(error) => self.count_failure(worker, &error),
        }
        None
    }

    fn leave_out(&mut self, worker: NodeId, reason: String, ask_again: Option<Instant>) {
        let member = self.members.entry(worker).or_default();
        let known = member.problem.replace(Problem { reason: reason.clone(), ask_again });
        if known.is_none_or(|known| known.reason != reason) {
            let name = self.node.name_of(worker);
            self.job.progress.tell(format!("not using {name}: {reason}"));
        }
    }

    /// Its owner has taken it back. It may still give us turns, but if it takes
    /// them back every time, it must not keep the job busy.
    pub fn leave_alone(&mut self, worker: NodeId) {
        let member = self.members.entry(worker).or_default();
        if member.is_welcome() {
            let reason = "its owner has taken it back".into();
            let ask_again = Some(Instant::now() + TIME_TO_ASK_AGAIN);
            member.problem = Some(Problem { reason, ask_again });
        }
    }

    pub fn count_failure(&mut self, worker: NodeId, error: &anyhow::Error) {
        let member = self.members.entry(worker).or_default();
        member.failures += 1;
        // Only once, even if several units were running there.
        if member.failures == MOST_FAILURES {
            let reason = format!("it failed {MOST_FAILURES} times in a row: {error:#}");
            self.leave_out(worker, reason, None);
        }
    }

    pub fn count_success(&mut self, worker: NodeId) {
        self.members.entry(worker).or_default().failures = 0;
    }

    pub fn exclude_liar(&mut self, worker: NodeId) {
        self.liars.insert(worker);
    }

    pub fn is_liar(&self, worker: NodeId) -> bool {
        self.liars.contains(&worker)
    }

    /// Whether we would give a unit to this worker.
    pub fn is_welcome(&self, worker: NodeId) -> bool {
        !self.is_liar(worker) && self.members.get(&worker).is_none_or(Member::is_welcome)
    }

    /// The names of the workers that have not answered yet.
    pub fn names_of_those_asked(&self) -> Vec<String> {
        let asked = self.members.iter().filter(|(_, member)| member.asked);
        asked.map(|(worker, _)| self.node.name_of(*worker)).collect()
    }

    pub fn is_waiting_for_answers(&self) -> bool {
        !self.answers.is_empty()
    }

    /// Whether at least one of the workers that are here `can_help`.
    pub fn can_anyone_help(&self, can_help: impl Fn(NodeId, Option<&MachineInfo>) -> bool) -> bool {
        let mut members = self.members.iter();
        members.any(|(worker, member)| {
            self.is_welcome(*worker) && can_help(*worker, member.machine.as_ref())
        })
    }
}

impl Member {
    fn is_welcome(&self) -> bool {
        let is_over =
            |problem: &Problem| problem.ask_again.is_some_and(|time| time <= Instant::now());
        self.problem.as_ref().is_none_or(is_over)
    }
}
