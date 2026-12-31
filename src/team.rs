//! The machines that may work on a job: which ones to ask for an offer or for a
//! turn, and which ones to leave out.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{Local, Timelike};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::availability::{Availability, on_the_clock};
use crate::gpu_memory;
use crate::job::Needs;
use crate::jobs::Job;
use crate::ledger::TrustedNode;
use crate::net::waking::Waking;
use crate::net::{self, NodeId};
use crate::node::Node;
use crate::offers::{self, Offer};
use crate::quantity::TimeSpan;
use crate::requester::{self, Answer, GrantedTurn};
use crate::runner::MachineInfo;

/// A worker that fails this many times in a row gets a rest.
const MOST_FAILURES: u32 = 2;
/// A worker that refuses is asked again after this time. Its owner may lend
/// more by then, or the hours in which it lends may have begun. An offer is not
/// good for longer either, because others may have arrived there.
const TIME_TO_ASK_AGAIN: Duration = Duration::from_secs(60);
/// A connection that has just broken may still seem to be there for a moment.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_millis(300);
/// However often a worker fails, it does not rest for longer than this.
const LONGEST_REST: Duration = Duration::from_secs(3600);
/// A unit may take this many times longer than the ones before it.
const MARGIN: f64 = 1.25;
/// For a job that takes less than this it is not worth waking other machines.
const SHORT_JOB: Duration = Duration::from_secs(30);

pub struct Team {
    node: Arc<Node>,
    job: Arc<Job>,
    members: BTreeMap<NodeId, Member>,
    /// Those that gave a wrong result. They get nothing more from this job.
    liars: BTreeSet<NodeId>,
    /// The turns that we are waiting for.
    turns: Questions<GrantedTurn>,
    /// The offers that we are waiting for. Only whole jobs need them.
    offers: Questions<Option<Offer>>,
    /// Reports when nodes arrive, leave, or are lent in another way.
    changes: watch::Receiver<()>,
    /// Those that were away when the job began, or when our owner chose other machines
    /// for it, and that can be woken. Each of them is woken once: whoever puts one back
    /// to sleep wants to be left alone.
    asleep: Vec<TrustedNode>,
    time_to_wake: Instant,
}

/// Those that we have asked for something, and when.
type Questions<T> = JoinSet<(NodeId, Instant, Result<Answer<T>>)>;

#[derive(Default)]
struct Member {
    /// We are waiting for this worker to give us a turn.
    asked: bool,
    /// We are waiting to hear what it could do.
    asked_for_offer: bool,
    /// What it has said that it could do, if we have asked.
    said: Option<Said>,
    /// Known once it has given us the first offer or turn.
    machine: Option<MachineInfo>,
    /// Until when it was lent when we asked, as far as we knew.
    availability: Availability,
    /// How much work its last unit took. This says more than the units of
    /// others, because no machine is as fast as its speed in everything.
    last_work: Option<f64>,
    /// How many times in a row it has failed, and when it did last.
    failures: u32,
    last_failure: Option<Instant>,
    /// Its owner has taken it back, or it has no room for the files of one more
    /// unit. So it gets nothing before this time.
    resting_until: Option<Instant>,
    /// Our owner knows that it could run more units if it had more room.
    has_lacked_room: bool,
    /// Why it gets no units, if so.
    problem: Option<Problem>,
}

struct Said {
    /// Missing if its version of Mulo is too old to say.
    offer: Option<Offer>,
    ask_again: Instant,
}

struct Problem {
    reason: String,
    /// The worker is asked again at this time, or earlier if it is lent in
    /// another way. If this is missing, it has to leave and come back.
    ask_again: Option<Instant>,
}

impl Team {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Team {
        Team {
            asleep: those_asleep(&node),
            time_to_wake: Instant::now() + SHORT_JOB,
            job,
            members: BTreeMap::new(),
            liars: BTreeSet::new(),
            turns: JoinSet::new(),
            offers: JoinSet::new(),
            changes: node.network.changes(),
            node,
        }
    }

    /// Asks for a turn every worker that `can_help`, unless it has not answered
    /// yet. We know nothing about its machine until it gives us the first answer.
    pub fn ask_for_turns(
        &mut self,
        needs: &Needs,
        can_help: impl Fn(NodeId, Option<&MachineInfo>) -> bool,
    ) {
        for worker in self.look_around() {
            let member = self.members.entry(worker).or_default();
            if member.asked || !can_help(worker, member.machine.as_ref()) {
                continue;
            }
            member.asked = true;
            member.availability = self.node.network.availability_of(worker);
            let (node, needs, asked_at) = (self.node.clone(), needs.clone(), Instant::now());
            self.turns.spawn(async move {
                let ask = async {
                    let limits = &needs.limits;
                    if let Some(why) = gpu_memory::is_not_understood(&node, worker, limits).await {
                        return Ok(Answer::No(why));
                    }
                    let conversation = node.talk_to(worker).await?;
                    requester::ask_for_turn(worker, conversation, &needs).await
                };
                let answer = ask.await;
                (worker, asked_at, answer)
            });
        }
    }

    /// Asks the workers what they could do for a unit, unless they have said it less
    /// than a minute ago.
    pub fn ask_for_offers(&mut self, needs: &Needs) {
        for worker in self.look_around() {
            let member = self.members.entry(worker).or_default();
            let is_fresh = |said: &Said| said.ask_again > Instant::now();
            if member.asked_for_offer || member.said.as_ref().is_some_and(is_fresh) {
                continue;
            }
            member.asked_for_offer = true;
            member.availability = self.node.network.availability_of(worker);
            let (node, needs, asked_at) = (self.node.clone(), needs.clone(), Instant::now());
            self.offers
                .spawn(async move { (worker, asked_at, offers::ask(&node, worker, &needs).await) });
        }
    }

    /// Finds out who is here. Returns those that we may ask for something.
    fn look_around(&mut self) -> BTreeSet<NodeId> {
        let mut present = self.node.workers();
        present.retain(|worker| self.job.may_run_on(*worker));
        if present.is_empty() || Instant::now() >= self.time_to_wake {
            self.wake_others();
        }
        // Whoever leaves and comes back later starts afresh.
        let is_asked = |member: &Member| member.asked || member.asked_for_offer;
        self.members.retain(|worker, member| is_asked(member) || present.contains(worker));
        for worker in &present {
            let member = self.members.entry(*worker).or_default();
            if member.availability != self.node.network.availability_of(*worker) {
                member.may_have_changed_its_mind();
            }
        }
        present.retain(|worker| self.is_welcome(*worker));
        present
    }

    /// Wakes the machines that are asleep, if this is a time when they are lent.
    fn wake_others(&mut self) {
        let (connected, hour) = (self.node.network.connected(), Local::now().hour());
        let is_time = |waking: &Waking| waking.hours.include(hour);
        let to_wake = |other: &mut TrustedNode| {
            self.job.may_run_on(other.id) && other.waking.as_ref().is_some_and(is_time)
        };
        for other in self.asleep.extract_if(.., to_wake) {
            // In the meantime it may have come by itself.
            if let Some(waking) = other.waking.filter(|_| !connected.contains(&other.id)) {
                let name = self.node.name_of(other.id);
                self.job.progress.tell(format!("waking {name}, in case it is asleep"));
                self.node.network.wake(waking);
            }
        }
    }

    /// Our owner has just chosen other machines for the job.
    pub fn choose_again(&mut self) {
        self.stop_waiting_for_turns();
        self.asleep = those_asleep(&self.node);
    }

    /// Takes back our requests that nobody has answered yet.
    pub fn stop_waiting_for_turns(&mut self) {
        self.turns = JoinSet::new();
        self.members.values_mut().for_each(|member| member.asked = false);
    }

    /// Waits until a worker gives us a turn, and has time to use it for a unit
    /// that takes the `usual_work`. Returns nothing if something else happens
    /// that makes it worth asking again.
    pub async fn wait_for_turn(&mut self, usual_work: f64) -> Result<Option<GrantedTurn>> {
        let now = Instant::now();
        let times = self.members.values().flat_map(Member::times_to_ask_again);
        let ask_again = times.chain([self.time_to_wake]).filter(|time| *time > now).min();
        tokio::select! {
            Some(answer) = self.turns.join_next() => {
                let (worker, asked_at, answer) = answer?;
                Ok(self.hear_turn(worker, asked_at, answer, usual_work))
            }
            Some(answer) = self.offers.join_next() => {
                let (worker, asked_at, answer) = answer?;
                self.hear_offer(worker, asked_at, answer);
                Ok(None)
            }
            Ok(()) = self.changes.changed() => Ok(None),
            () = tokio::time::sleep_until(ask_again.unwrap_or(now)), if ask_again.is_some() => {
                Ok(None)
            }
        }
    }

    fn hear_turn(
        &mut self,
        worker: NodeId,
        asked_at: Instant,
        answer: Result<Answer<GrantedTurn>>,
        usual_work: f64,
    ) -> Option<GrantedTurn> {
        self.members.entry(worker).or_default().asked = false;
        let turn = self.what_it_grants(worker, asked_at, answer)?;
        let member = self.members.entry(worker).or_default();
        member.machine = Some(turn.machine.clone());
        let seconds = member.last_work.unwrap_or(usual_work) / turn.machine.speed;
        if let Some(reason) = lack_of_time(self.node.network.availability_of(worker), seconds) {
            self.leave_out(worker, reason, Some(Instant::now() + TIME_TO_ASK_AGAIN));
            return None;
        }
        member.problem = None;
        Some(turn)
    }

    fn hear_offer(
        &mut self,
        worker: NodeId,
        asked_at: Instant,
        answer: Result<Answer<Option<Offer>>>,
    ) {
        self.members.entry(worker).or_default().asked_for_offer = false;
        if let Some(offer) = self.what_it_grants(worker, asked_at, answer) {
            let member = self.members.entry(worker).or_default();
            if let Some(offer) = &offer {
                member.machine = Some(offer.machine.clone());
            }
            let ask_again = Instant::now() + TIME_TO_ASK_AGAIN;
            member.said = Some(Said { offer, ask_again });
        }
    }

    /// What we have asked a worker for, if it says yes. Otherwise takes note of what
    /// is wrong.
    fn what_it_grants<T>(
        &mut self,
        worker: NodeId,
        asked_at: Instant,
        answer: Result<Answer<T>>,
    ) -> Option<T> {
        // Something may have gone wrong there since we asked, and a yes must not
        // bring it back.
        if !self.members.entry(worker).or_default().is_welcome() {
            return None;
        }
        if answer.as_ref().is_err_and(net::is_out_of_reach) {
            // The network may notice it only in a moment. By then, another machine could have
            // begun with what this one is going to do by itself.
            self.node.jobs.keepers.lose_sight(self.job.number, worker);
        }
        match answer {
            Ok(Answer::Yes(granted)) => return Some(granted),
            Ok(Answer::No(reason)) => {
                self.leave_out(worker, reason, Some(Instant::now() + TIME_TO_ASK_AGAIN));
            }
            // Its owner has just stopped it, so there is nothing wrong with it.
            Err(error) if net::means_goodbye(&error) => self.leave_alone(worker),
            // It had not begun to do anything for us, so nothing is lost. And it may be back
            // already, even before we have noticed that it was gone.
            Err(error) if net::is_out_of_reach(&error) => {
                let member = self.members.entry(worker).or_default();
                member.resting_until = Some(Instant::now() + TIME_TO_TRY_AGAIN);
            }
            Err(error) => self.count_failure(worker, asked_at, &error),
        }
        None
    }

    /// Gives no more units to a worker, at least until it is time to ask again.
    pub fn leave_out(&mut self, worker: NodeId, reason: String, ask_again: Option<Instant>) {
        let member = self.members.entry(worker).or_default();
        let known = member.problem.replace(Problem { reason: reason.clone(), ask_again });
        if known.is_none_or(|known| known.reason != reason) {
            let name = self.node.name_of(worker);
            self.job.progress.tell(format!("not using {name}: {reason}"));
        }
    }

    /// Its owner has taken it back. Whatever it says, it gets nothing for a
    /// while: if it stops every unit, it must not keep the job busy.
    pub fn leave_alone(&mut self, worker: NodeId) {
        let member = self.members.entry(worker).or_default();
        member.resting_until = Some(Instant::now() + TIME_TO_ASK_AGAIN);
    }

    /// The files of other units leave no room for those of one more. It is worth
    /// asking again after a while, or once it has done one of ours.
    pub fn wait_for_room_on(&mut self, worker: NodeId) {
        self.leave_alone(worker);
        let member = self.members.entry(worker).or_default();
        if !mem::replace(&mut member.has_lacked_room, true) {
            self.job.progress.tell(format!(
                "{} has no room for the files of more units at once: its owner can change this \
                 with \"mulo share --cache\"",
                self.node.name_of(worker)
            ));
        }
    }

    /// Something has failed that this worker was doing for us `since` then.
    pub fn count_failure(&mut self, worker: NodeId, since: Instant, error: &anyhow::Error) {
        let member = self.members.entry(worker).or_default();
        // When a machine disappears, all that it was doing fails, but this is only
        // one failure. The machine may even be back already.
        if member.last_failure.is_some_and(|last| since < last) {
            return;
        }
        member.last_failure = Some(Instant::now());
        member.failures += 1;
        let failures = member.failures;
        if failures >= MOST_FAILURES {
            let rest = time_to_rest(failures);
            let reason = format!(
                "it failed {failures} times in a row, and will be asked again in {}: {error:#}",
                TimeSpan(rest.as_secs()).in_words()
            );
            self.leave_out(worker, reason, Some(Instant::now() + rest));
        }
    }

    pub fn count_success(&mut self, worker: NodeId, work: f64) {
        let member = self.members.entry(worker).or_default();
        member.failures = 0;
        member.last_work = Some(work);
        member.resting_until = None;
    }

    pub fn exclude_liar(&mut self, worker: NodeId) {
        self.liars.insert(worker);
    }

    pub fn is_liar(&self, worker: NodeId) -> bool {
        self.liars.contains(&worker)
    }

    /// Whether we would give a unit to this worker.
    pub fn is_welcome(&self, worker: NodeId) -> bool {
        let has_no_problem = self.members.get(&worker).is_none_or(Member::is_welcome);
        self.job.may_run_on(worker) && !self.is_liar(worker) && has_no_problem
    }

    /// Whether some other machine has shown that it can work on this job, or has said
    /// so.
    pub fn has_someone_besides(&self, worker: NodeId) -> bool {
        let mut members = self.members.iter();
        members.any(|(other, member)| {
            *other != worker && member.machine.is_some() && self.is_welcome(*other)
        })
    }

    /// The workers that could run a unit, with what they offer. This is missing if
    /// their version of Mulo is too old to say.
    pub fn offers(&self) -> impl Iterator<Item = (NodeId, Option<&Offer>)> {
        let welcome = self.members.iter().filter(|(worker, _)| self.is_welcome(**worker));
        welcome.filter_map(|(worker, member)| Some((*worker, member.said.as_ref()?.offer.as_ref())))
    }

    pub fn is_waiting_for_offers(&self) -> bool {
        !self.offers.is_empty()
    }

    /// The names of the workers that have not answered yet.
    pub fn names_of_those_asked(&self) -> Vec<String> {
        let asked = self.members.iter().filter(|(_, member)| member.asked);
        asked.map(|(worker, _)| self.node.name_of(*worker)).collect()
    }

    pub fn is_waiting_for_turns(&self) -> bool {
        !self.turns.is_empty()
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
        let is_over = |time: Instant| time <= Instant::now();
        let may_be_solved = |problem: &Problem| problem.ask_again.is_some_and(is_over);
        self.resting_until.is_none_or(is_over) && self.problem.as_ref().is_none_or(may_be_solved)
    }

    fn times_to_ask_again(&self) -> impl Iterator<Item = Instant> {
        let problem = self.problem.as_ref().and_then(|problem| problem.ask_again);
        let offer = self.said.as_ref().map(|said| said.ask_again);
        [self.resting_until, problem, offer].into_iter().flatten()
    }

    /// Its owner now lends it in another way than when we asked. So it is worth
    /// asking again, even if its refusal has only just arrived.
    fn may_have_changed_its_mind(&mut self) {
        if let Some(Problem { ask_again: Some(time), .. }) = &mut self.problem {
            *time = Instant::now();
        }
    }
}

/// Those that are not here, and that we know how to wake.
fn those_asleep(node: &Node) -> Vec<TrustedNode> {
    let connected = node.network.connected();
    let mut others = node.ledger.trusted_nodes().unwrap_or_default();
    others.retain(|other| other.waking.is_some() && !connected.contains(&other.id));
    others
}

/// How long a worker gets nothing after so many failures in a row. Its problem may
/// be over in a minute, but as long as it is not, every new attempt costs time.
fn time_to_rest(failures: u32) -> Duration {
    let times = 2_u32.saturating_pow(failures - MOST_FAILURES);
    (TIME_TO_ASK_AGAIN * times).min(LONGEST_REST)
}

/// Says why a unit that takes this many seconds would not end before its worker
/// is taken back, if so. As long as nobody knows how long a unit takes, it is
/// worth trying: then it seems to take none.
fn lack_of_time(availability: Availability, seconds: f64) -> Option<String> {
    let Availability::Until(end) = availability else { return None };
    let time_left = availability.time_left()?.0 as f64;
    let time_needed = TimeSpan(seconds.round() as u64).in_words();
    (seconds * MARGIN > time_left).then(|| {
        format!("it is lent until {}, and a unit takes about {time_needed}", on_the_clock(end))
    })
}

#[cfg(test)]
mod tests {
    use chrono::Local;

    use super::*;

    #[test]
    fn a_rest_doubles_with_every_failure_up_to_an_hour() {
        let minutes = |failures| time_to_rest(failures).as_secs() / 60;
        assert_eq!((2..9).map(minutes).collect::<Vec<_>>(), [1, 2, 4, 8, 16, 32, 60]);
        assert_eq!(minutes(u32::MAX), 60);
    }

    #[test]
    fn a_unit_needs_some_time_to_spare() {
        let ten_minutes = Duration::from_secs(600);
        let lent = Availability::Until(Local::now() + ten_minutes);
        for minutes in [0.0, 1.0, 7.9] {
            assert_eq!(lack_of_time(lent, 60.0 * minutes), None, "{minutes}");
        }
        let reason = lack_of_time(lent, 60.0 * 8.2).unwrap();
        assert!(reason.ends_with(", and a unit takes about 8 minutes"), "{reason}");
        assert!(lack_of_time(lent, f64::INFINITY).is_some());
        // Whoever gives us a turn is lent, whatever it said before.
        for unknown in [Availability::Always, Availability::NotNow] {
            assert_eq!(lack_of_time(unknown, f64::INFINITY), None);
        }
    }
}
