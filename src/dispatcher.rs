//! Decides where each whole job of our owner goes, and after which others.
//!
//! A job is whole if its rounds have a single unit, like those of any common
//! training. One machine at a time works on it, so it should be the one where the
//! job ends first. This depends on the other whole jobs too: a fast machine may be
//! done with three of them, one after the other, before a slow one is done with one.
//!
//! So each whole job asks the machines what they could do, writes down here what it
//! has heard, and reads where it goes. Jobs that are split need none of this, because
//! their units go to all machines at once.
//!
//! The jobs go in the order in which they were sent, unless our owner puts some of them
//! first. But nobody interrupts a round that is running.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, timeout};

use crate::jobs::Job;
use crate::machine::Device;
use crate::net::NodeId;
use crate::node::Node;
use crate::offers::Offer;
use crate::quantity::Size;
use crate::runner::SLOWDOWN;

/// A job that has begun on a machine moves only if elsewhere the rest takes less
/// than this part of the time. What we expect is never exact, and every move costs
/// something.
const WORTH_MOVING: f64 = 0.5;
/// As long as nobody knows how long any job takes, assume that the fastest machine
/// needs these seconds. So a slow line counts from the beginning.
const USUAL_SECONDS: f64 = 600.0;
/// How long a job waits for one that was sent just before it, and is still reading
/// its files.
const TIME_TO_GET_READY: Duration = Duration::from_secs(1);

/// Where the whole jobs of our owner go.
#[derive(Default)]
pub struct Dispatcher(watch::Sender<Table>);

/// The jobs that want a machine or have one, by their number, and the places that
/// they get. All of these are decided together, every time that something changes. So
/// no job sees another plan than the others.
#[derive(Default)]
struct Table {
    jobs: BTreeMap<u32, WholeJob>,
    places: BTreeMap<u32, Place>,
}

#[derive(Debug, Clone, PartialEq)]
struct WholeJob {
    /// Those with a larger one come first.
    precedence: u32,
    rest: Rest,
    /// The machine that has started its last round.
    home: Option<NodeId>,
    /// When it has started, if the round is still running there.
    running_since: Option<Instant>,
}

/// What is left to do of a whole job, and who could do it.
#[derive(Debug, Clone, PartialEq)]
pub struct Rest {
    /// The job is still hearing what the machines could do. Those that were sent
    /// after it have to wait until it has chosen.
    pub is_asking: bool,
    /// The part of a machine that it needs.
    pub cpus: u32,
    pub memory: Size,
    pub rounds: u32,
    /// With the one that is running.
    pub rounds_left: u32,
    /// How much work a round is, if anyone knows.
    pub work: Option<f64>,
    pub choices: BTreeMap<NodeId, Choice>,
}

/// A machine that could do the rest of a job.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// Missing if its version of Mulo is too old to say what it could do.
    pub offer: Option<Offer>,
    /// The round that is to do has already gone wrong there.
    pub has_failed: bool,
    /// How much work a round has taken there, if it has done one. This says more
    /// than the rounds of others, because no machine is as fast as its speed in
    /// everything.
    pub work: Option<f64>,
    /// How many seconds files have to travel before its first round.
    pub seconds_to_begin: f64,
    /// The same, for what travels in every round.
    pub seconds_per_round: f64,
}

/// Where and when a job is done, if all goes as expected.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub machine: NodeId,
    /// What has to end there first, if there is no room for both.
    pub after: Option<Before>,
    /// A job that runs there at the same time, if this makes both slower.
    pub beside: Option<u32>,
    /// In seconds from the moment of the plan.
    pub start: f64,
    /// How many seconds it takes from there.
    pub seconds: f64,
    /// Whether anyone knows how much work it is, and also those before it. Otherwise
    /// this only helps to compare the machines.
    pub is_known: bool,
}

/// What a job has to wait for on a machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Before {
    Job(u32),
    /// This one comes later, but it is running a round.
    RoundOf(u32),
}

/// Where all jobs go.
struct Plan<'a> {
    jobs: &'a BTreeMap<u32, WholeJob>,
    us: NodeId,
    now: Instant,
    /// How much work a job is of which nobody knows it.
    usual_work: f64,
    places: BTreeMap<u32, Place>,
}

/// The seat of a job at the table where all this is decided. Dropping it leaves the
/// table.
pub struct Seat {
    node: Arc<Node>,
    job: Arc<Job>,
    changes: watch::Receiver<Table>,
    /// Reports when our owner puts the job before the others.
    precedence: watch::Receiver<u32>,
    /// Where our owner knows that the job goes, and after which other.
    known: Option<(NodeId, Option<Before>)>,
}

/// Lets the jobs that come before this one go first, if they are about to be ready. One
/// that needs more time does not keep the others waiting.
pub async fn wait_for_earlier_jobs(node: &Node, job: &Job) {
    let is_done = |number: &u32| node.jobs.find(*number).is_ok_and(|other| other.is_done());
    let is_coming = |other: &Arc<Job>, table: &Table| {
        other.comes_before(job)
            && other.manifest.is_whole()
            && !other.has_ended()
            && other.waits_for.iter().all(is_done)
            && !table.jobs.contains_key(&other.number)
    };
    let mut changes = node.dispatcher.0.subscribe();
    let all_are_here =
        changes.wait_for(|table| !node.jobs.list().iter().any(|other| is_coming(other, table)));
    let _ = timeout(TIME_TO_GET_READY, all_are_here).await;
}

impl Dispatcher {
    /// Lets a job change what it has written down, or leave, if `job` is missing.
    fn update(&self, number: u32, job: Option<WholeJob>, us: NodeId) {
        self.0.send_if_modified(|table| {
            if table.jobs.get(&number) == job.as_ref() {
                return false;
            }
            table.jobs.remove(&number);
            table.jobs.extend(job.map(|job| (number, job)));
            table.places = Plan::of(&table.jobs, us).places;
            true
        });
    }

    /// Where a job would be done if it looked for a machine now, for an owner who has not
    /// decided yet. The place where it ends first comes first. Also returns the machine
    /// that it would choose by itself.
    pub fn places_for(
        &self,
        number: u32,
        precedence: u32,
        rest: Rest,
        us: NodeId,
    ) -> (Vec<Place>, Option<NodeId>) {
        let mut jobs = self.0.borrow().jobs.clone();
        // It may be here already.
        let home = jobs.remove(&number).and_then(|job| job.home);
        // Those that were sent after it come before it only if they have begun.
        jobs.retain(|other, job| {
            job.precedence > precedence || *other < number || job.home().is_some()
        });
        jobs.values_mut().for_each(|job| job.rest.is_asking = false);
        let job = WholeJob { precedence, rest, home, running_since: None };
        jobs.insert(number, job.clone());

        let mut plan = Plan::of(&jobs, us);
        let choice = plan.places.remove(&number).map(|place| place.machine);
        plan.places.retain(|other, _| jobs[other].precedence >= precedence);
        plan.add_rounds_of_those_after(precedence);
        let machines = job.rest.choices.keys();
        let mut places: Vec<_> = machines.map(|machine| plan.place_on(*machine, &job)).collect();
        places.sort_by(|a, b| plan.compare(a, b));
        (places, choice)
    }

    /// How many seconds are left until the end of a whole job, if anyone knows. This counts
    /// those that come before it.
    pub fn seconds_left(&self, number: u32) -> Option<f64> {
        let table = self.0.borrow();
        table.places.get(&number).filter(|place| place.is_known).map(Place::end)
    }

    /// The machines that are working on a job now. A whole one also has its machine between
    /// a round and the next, when nothing is running. But if the job waits for that machine
    /// to come back, nobody can see what is going on there.
    pub fn machines_of(&self, job: &Job) -> BTreeSet<NodeId> {
        let (running, is_waiting) = (job.runs_on(), job.progress.report().waiting_for.is_some());
        let between_two_rounds = || self.0.borrow().home_of(job.number).into_iter().collect();
        if running.is_empty() && !is_waiting { between_two_rounds() } else { running }
    }
}

impl Table {
    /// The machine that has begun a job and is about to go on with it. There is none if
    /// the job has to wait for another one first, or moves elsewhere.
    fn home_of(&self, number: u32) -> Option<NodeId> {
        let place = self.places.get(&number).filter(|place| place.after.is_none())?;
        self.jobs.get(&number)?.home().filter(|home| *home == place.machine)
    }
}

impl Place {
    fn end(&self) -> f64 {
        self.start + self.seconds
    }
}

/// As in `after job 3`.
impl fmt::Display for Before {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Before::Job(number) => write!(text, "job {number}"),
            Before::RoundOf(number) => write!(text, "the round of job {number} that is running"),
        }
    }
}

impl Rest {
    /// How much work a round is on this machine, if anyone knows.
    pub fn work_on(&self, machine: NodeId) -> Option<f64> {
        self.choices[&machine].work.or(self.work)
    }
}

impl Seat {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Seat {
        let (changes, precedence) = (node.dispatcher.0.subscribe(), job.precedence.subscribe());
        Seat { node, job, changes, precedence, known: None }
    }

    /// The job wants a machine for its next round, or for the one that has just gone
    /// wrong.
    pub fn look_for_a_place(&self, rest: Rest) {
        let (home, precedence) = (self.as_we_said().and_then(|job| job.home), self.precedence());
        self.say(WholeJob { precedence, rest, home, running_since: None });
    }

    /// A round of the job is running on this machine. Returns whether the one before was
    /// elsewhere, or there was none.
    pub fn has_started_on(&self, machine: NodeId, since: Instant) -> bool {
        let Some(job) = self.as_we_said() else { return false };
        let is_new_home = job.home != Some(machine);
        let (home, running_since, precedence) = (Some(machine), Some(since), self.precedence());
        self.say(WholeJob { precedence, home, running_since, ..job });
        is_new_home
    }

    /// The job has not begun anywhere, and wants nothing for the moment.
    pub fn give_up(&self) {
        self.node.dispatcher.update(self.job.number, None, self.node.id);
    }

    fn precedence(&self) -> u32 {
        *self.precedence.borrow()
    }

    fn as_we_said(&self) -> Option<WholeJob> {
        self.node.dispatcher.0.borrow().jobs.get(&self.job.number).cloned()
    }

    fn say(&self, job: WholeJob) {
        self.node.dispatcher.update(self.job.number, Some(job), self.node.id);
    }

    /// Where the job goes now, and the machines that have other whole jobs to do. The
    /// place is missing while the job is still asking, and if nobody can do it.
    pub fn place(&mut self) -> (Option<Place>, BTreeSet<NodeId>) {
        let table = self.changes.borrow_and_update();
        let job = table.jobs.get(&self.job.number);
        let has_chosen = job.is_some_and(|job| !job.rest.is_asking);
        let place = table.places.get(&self.job.number).filter(|_| has_chosen).cloned();
        let others = table.places.iter().filter(|(number, _)| **number != self.job.number);
        let busy = others.map(|(_, place)| place.machine).collect();
        let home = job.and_then(WholeJob::home);
        drop(table);
        self.tell_the_news(place.as_ref(), home);
        (place, busy)
    }

    /// Tells our owner where the job goes, every time that this changes. `home` is the
    /// machine that could go on with it.
    fn tell_the_news(&mut self, place: Option<&Place>, home: Option<NodeId>) {
        let place = place.map(|place| (place.machine, place.after));
        if place == self.known {
            return;
        }
        self.known = place;
        let progress = &self.job.progress;
        let after = place.and_then(|(_, after)| after);
        progress.show_waiting_for(after.map(|before| before.to_string()));
        let Some((machine, after)) = place else { return };
        let name = self.node.name_of(machine);
        if let Some(before) = after {
            progress.show_expected_end(None);
            progress.tell(match before {
                Before::Job(_) => format!("waiting for {before}, which comes first on {name}"),
                Before::RoundOf(_) => format!("waiting for {before} on {name}"),
            });
        } else if let Some(home) = home.filter(|home| *home != machine) {
            progress.tell(format!(
                "moving from {} to {name}, where the rest takes less than half the time",
                self.node.name_of(home)
            ));
        }
    }

    /// Waits until its place may have changed, or our owner has put the job before others.
    pub async fn wait_for_changes(&mut self) {
        // None of these can fail as long as there are the node and the job.
        tokio::select! {
            _ = self.changes.changed() => {}
            _ = self.precedence.changed() => {}
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.give_up();
    }
}

impl WholeJob {
    /// The machine that goes on with the job, unless it has left or failed.
    fn home(&self) -> Option<NodeId> {
        let choice = self.rest.choices.get(&self.home?)?;
        self.home.filter(|_| !choice.has_failed)
    }
}

impl Plan<'_> {
    fn of(jobs: &BTreeMap<u32, WholeJob>, us: NodeId) -> Plan<'_> {
        let (now, usual_work) = (Instant::now(), usual_work(jobs));
        let mut plan = Plan { jobs, us, now, usual_work, places: BTreeMap::new() };
        let precedences: BTreeSet<u32> = jobs.values().map(|job| job.precedence).collect();
        for precedence in precedences.into_iter().rev() {
            plan.places.retain(|number, _| jobs[number].precedence > precedence);
            plan.add_rounds_of_those_after(precedence);
            if !plan.add_all_with(precedence) {
                break;
            }
        }
        plan
    }

    /// Finds a place for the jobs with this precedence. Returns false if one of them is
    /// still asking, which keeps those after it waiting.
    fn add_all_with(&mut self, precedence: u32) -> bool {
        let all = self.jobs.iter().filter(|(_, job)| job.precedence == precedence);
        // Whatever has begun keeps its machine, before anyone else gets one.
        for (number, job) in all.clone() {
            let place = job.home().map(|home| self.place_on(home, job));
            self.places.extend(place.map(|place| (*number, place)));
        }
        // Between two rounds it may move, if this is really worth it.
        for (number, job) in all.clone().filter(|(_, job)| job.running_since.is_none()) {
            if let Some(here) = self.places.remove(number) {
                let is_better = |best: &Place| best.end() < here.end() * WORTH_MOVING;
                let place = self.best_place(job).filter(is_better).unwrap_or(here);
                self.places.insert(*number, place);
            }
        }
        // Then come the others, in the order in which they were sent.
        for (number, job) in all.filter(|(_, job)| job.home().is_none()) {
            if job.rest.is_asking {
                return false;
            }
            let place = self.best_place(job);
            self.places.extend(place.map(|place| (*number, place)));
        }
        true
    }

    /// Nobody interrupts a round that is running, not even for a job that comes first. So
    /// of the jobs with less precedence, these rounds count and nothing else.
    fn add_rounds_of_those_after(&mut self, precedence: u32) {
        let after = self.jobs.iter().filter(|(_, job)| job.precedence < precedence);
        for (number, job) in after.filter(|(_, job)| job.running_since.is_some()) {
            let Some(machine) = job.home() else { continue };
            let is_known = job.rest.work_on(machine).is_some();
            let (seconds, _) = self.seconds_on(machine, job);
            let place = Place { machine, after: None, beside: None, start: 0.0, seconds, is_known };
            self.places.insert(*number, place);
        }
    }

    /// Where a job would end first, if anyone can do it.
    fn best_place(&self, job: &WholeJob) -> Option<Place> {
        let choices = &job.rest.choices;
        let places = || choices.keys().map(|machine| self.place_on(*machine, job));
        let in_order = |a: &Place, b: &Place| self.compare(a, b);
        // What has gone wrong somewhere may go well elsewhere. But it is not worth
        // waiting for this: trying again there says more.
        let can_try = |place: &Place| {
            let is_free = place.after.is_none() && place.seconds.is_finite();
            is_free && !choices[&place.machine].has_failed
        };
        let has_failed = choices.values().any(|choice| choice.has_failed);
        let elsewhere = places().filter(|place| has_failed && can_try(place)).min_by(in_order);
        elsewhere.or_else(|| places().min_by(in_order))
    }

    /// The place where a job ends first is the lesser one.
    fn compare(&self, a: &Place, b: &Place) -> Ordering {
        let (one, other) = (a.end().total_cmp(&b.end()), a.start.total_cmp(&b.start));
        // If this changes nothing, better our own machine.
        one.then(other).then((a.machine != self.us).cmp(&(b.machine != self.us)))
    }

    /// The place that a job gets on a machine, after those that have one there.
    fn place_on(&self, machine: NodeId, job: &WholeJob) -> Place {
        let (round, other_rounds) = self.seconds_on(machine, job);
        let is_running = job.running_since.is_some();
        let (start, first, pause) = if !is_running {
            let (start, first) = self.first_start(machine, job, 0.0);
            (start, first, 0.0)
        } else if other_rounds > 0.0 {
            // Nobody interrupts its round. But before the next one, those that come first
            // may get the machine.
            let (goes_on, first) = self.first_start(machine, job, round);
            (0.0, first, goes_on - round)
        } else {
            (0.0, None, 0.0)
        };
        let is_known =
            job.rest.work_on(machine).is_some() && first.is_none_or(|it| self.places[&it].is_known);
        let after = first.filter(|_| !is_running).map(|number| {
            let comes_later = self.jobs[&number].precedence < job.precedence;
            if comes_later { Before::RoundOf(number) } else { Before::Job(number) }
        });

        let goes_on = start + round + pause;
        let mut neighbours = self.neighbours(machine, job, start, start + round);
        neighbours.extend(self.neighbours(machine, job, goes_on, goes_on + other_rounds));
        let beside = neighbours.first().map(|(number, _)| *number);
        let time_together: f64 = neighbours.iter().map(|(_, seconds)| seconds).sum();
        let seconds = round + pause + other_rounds + SLOWDOWN * time_together;
        Place { machine, after, beside, start, seconds, is_known }
    }

    /// When there is room for a job on a machine, from this moment on, and which other one
    /// has to end there first.
    fn first_start(&self, machine: NodeId, job: &WholeJob, from: f64) -> (f64, Option<u32>) {
        let there = || self.places.iter().filter(|(_, place)| place.machine == machine);
        let ends = there().map(|(number, place)| (place.end(), Some(*number)));
        // Sorting keeps the order of those at the same time. So if there is room at once,
        // nobody waits for a round that is late.
        let mut starts = vec![(from, None)];
        starts.extend(ends.filter(|(end, _)| *end >= from));
        starts.sort_by(|a, b| a.0.total_cmp(&b.0));

        let is_possible = |start: f64, first: Option<u32>| {
            // A round that is late may end at any moment, but until then it is still there.
            // Those that still have to start count too. Otherwise small jobs would go
            // first, and one that needs much room could wait forever.
            let is_there =
                |place: &Place| place.end() > start || first.is_none() && place.end() == start;
            let others = there().filter(|(_, place)| is_there(place)).map(|(other, _)| *other);
            self.is_there_room(machine, job, others)
        };
        // Once all of them have ended there is room.
        starts.into_iter().find(|(start, first)| is_possible(*start, *first)).unwrap()
    }

    /// The jobs that would slow this one down on a machine, if it ran there from `start`
    /// to `end`, and for how many seconds each of them is there too.
    fn neighbours(&self, machine: NodeId, job: &WholeJob, start: f64, end: f64) -> Vec<(u32, f64)> {
        let mut neighbours = Vec::new();
        for (number, place) in &self.places {
            let seconds = place.end().min(end) - place.start.max(start);
            // Whoever uses the GPU leaves the processors to the others.
            let both_need_processors =
                !uses_gpu(job, machine) && !uses_gpu(&self.jobs[number], machine);
            if place.machine == machine && both_need_processors && seconds > 0.0 {
                neighbours.push((*number, seconds));
            }
        }
        neighbours
    }

    /// Whether a job can run on a machine together with these others.
    fn is_there_room(
        &self,
        machine: NodeId,
        job: &WholeJob,
        others: impl Iterator<Item = u32>,
    ) -> bool {
        let others: Vec<&WholeJob> = others.map(|number| &self.jobs[&number]).collect();
        let Some(offer) = offer_to(job, machine).filter(|_| !others.is_empty()) else {
            return others.is_empty();
        };
        let cpus: u32 = others.iter().map(|other| other.rest.cpus).sum();
        let memory: u64 = others.iter().map(|other| other.rest.memory.0).sum();
        cpus + job.rest.cpus <= offer.cpus
            && Size(memory + job.rest.memory.0) <= offer.memory
            && !(uses_gpu(job, machine) && others.iter().any(|other| uses_gpu(other, machine)))
    }

    /// How many seconds a machine needs for the next round of a job, or for the rest of the
    /// one that is running, and then for all the others, if nothing else runs there.
    fn seconds_on(&self, machine: NodeId, job: &WholeJob) -> (f64, f64) {
        let (rest, choice) = (&job.rest, &job.rest.choices[&machine]);
        let Some(offer) = choice.offer.as_ref().filter(|offer| offer.share > 0.0) else {
            // Nobody knows, or it has no time for us. So it comes after all others.
            return (f64::INFINITY, 0.0);
        };
        let usual_work = self.usual_work / f64::from(rest.rounds);
        let work = rest.work_on(machine).unwrap_or(usual_work);
        let round = work / (offer.machine.speed * offer.share) + choice.seconds_per_round;
        let passed = job.running_since.map_or(0.0, |since| (self.now - since).as_secs_f64());
        // A round that takes longer than expected may end at any moment.
        let this_round = (choice.seconds_to_begin + round - passed).max(0.0);
        (this_round, f64::from(rest.rounds_left.saturating_sub(1)) * round)
    }
}

fn offer_to(job: &WholeJob, machine: NodeId) -> Option<&Offer> {
    job.rest.choices.get(&machine)?.offer.as_ref()
}

fn uses_gpu(job: &WholeJob, machine: NodeId) -> bool {
    offer_to(job, machine).is_some_and(|offer| offer.machine.device == Device::Cuda)
}

/// How much work a job is of which nobody knows it: as much as the others.
fn usual_work(jobs: &BTreeMap<u32, WholeJob>) -> f64 {
    let rests = || jobs.values().map(|job| &job.rest);
    let known: Vec<f64> =
        rests().filter_map(|rest| Some(rest.work? * f64::from(rest.rounds))).collect();
    if known.is_empty() {
        let offers =
            rests().flat_map(|rest| rest.choices.values()).filter_map(|c| c.offer.as_ref());
        return offers.map(|offer| offer.machine.speed).fold(0.0, f64::max) * USUAL_SECONDS;
    }
    known.iter().sum::<f64>() / known.len() as f64
}

#[cfg(test)]
mod tests {
    use tokio::time::advance;

    use super::*;
    use crate::round::tests::someone;
    use crate::runner::MachineInfo;

    /// Ours is number 0.
    const LAPTOP: u8 = 0;
    const PC: u8 = 1;
    const TABLET: u8 = 2;

    /// What a machine of this speed says, if it has room for one job at a time.
    fn offer(speed: f64) -> Offer {
        let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed };
        Offer { machine, share: 1.0, cpus: 4, memory: Size::gigabytes(8) }
    }

    fn choice(offer: Offer) -> Choice {
        let (seconds_to_begin, seconds_per_round) = (0.0, 0.0);
        let (offer, has_failed, work) = (Some(offer), false, None);
        Choice { offer, has_failed, work, seconds_to_begin, seconds_per_round }
    }

    /// A training of ten rounds that nobody has begun. Any of these machines could do
    /// it, and this is how fast they are.
    fn training(work: Option<f64>, speeds: &[(u8, f64)]) -> WholeJob {
        let choices = speeds.iter().map(|(who, speed)| (someone(*who), choice(offer(*speed))));
        let rest = Rest {
            is_asking: false,
            cpus: 4,
            memory: Size::gigabytes(8),
            rounds: 10,
            rounds_left: 10,
            work,
            choices: choices.collect(),
        };
        WholeJob { precedence: 0, rest, home: None, running_since: None }
    }

    /// The same job, but its owner has put it before all those with less precedence.
    fn first(precedence: u32, job: WholeJob) -> WholeJob {
        WholeJob { precedence, ..job }
    }

    fn on(machine: u8, job: WholeJob) -> WholeJob {
        WholeJob { home: Some(someone(machine)), ..job }
    }

    fn running_on(machine: u8, job: WholeJob) -> WholeJob {
        WholeJob { running_since: Some(Instant::now()), ..on(machine, job) }
    }

    /// Jobs with the numbers 1, 2, and so on.
    fn numbered(jobs: Vec<WholeJob>) -> BTreeMap<u32, WholeJob> {
        (1..).zip(jobs).collect()
    }

    /// For each job, its machine and the job that has to end there first, or at least the
    /// round of it that is running.
    fn plan(jobs: Vec<WholeJob>) -> Vec<(u8, Option<u32>)> {
        let jobs = numbered(jobs);
        let plan = Plan::of(&jobs, someone(LAPTOP));
        let number = |machine| (0..9).find(|number| someone(*number) == machine).unwrap();
        let after = |place: &Place| place.after.map(number_in);
        plan.places.values().map(|place| (number(place.machine), after(place))).collect()
    }

    fn number_in(before: Before) -> u32 {
        let (Before::Job(number) | Before::RoundOf(number)) = before;
        number
    }

    /// When each of the jobs ends, in seconds.
    fn ends_of(jobs: Vec<WholeJob>) -> Vec<f64> {
        let jobs = numbered(jobs);
        let plan = Plan::of(&jobs, someone(LAPTOP));
        plan.places.values().map(Place::end).collect()
    }

    /// The same for the only one.
    fn end_of(job: WholeJob) -> f64 {
        ends_of(vec![job])[0]
    }

    /// The same job, but there is room for two of them on a machine.
    fn half(mut job: WholeJob) -> WholeJob {
        (job.rest.cpus, job.rest.memory) = (2, Size::gigabytes(4));
        job
    }

    /// The same job, but the pc has a GPU for it.
    fn on_gpu(mut job: WholeJob) -> WholeJob {
        let choice = job.rest.choices.get_mut(&someone(PC)).unwrap();
        choice.offer.as_mut().unwrap().machine.device = Device::Cuda;
        job
    }

    #[test]
    fn trainings_queue_for_a_fast_machine_as_long_as_this_is_quicker() {
        let training = training(None, &[(LAPTOP, 1.0), (PC, 3.5)]);
        let jobs = vec![training; 5];
        let places = [(PC, None), (PC, Some(1)), (PC, Some(2)), (LAPTOP, None), (PC, Some(3))];
        assert_eq!(plan(jobs), places);
    }

    #[test]
    fn trainings_on_equal_machines_each_get_their_own() {
        let training = training(None, &[(LAPTOP, 1.0), (PC, 1.0), (TABLET, 1.0)]);
        let places = plan(vec![training; 4]);
        let machines: BTreeSet<u8> = places[..3].iter().map(|(machine, _)| *machine).collect();
        assert_eq!((places[0], machines.len()), ((LAPTOP, None), 3));
        assert!(places[..3].iter().all(|(_, after)| after.is_none()), "{places:?}");
        assert_eq!(places[3], (LAPTOP, Some(1)));
    }

    #[test]
    fn trainings_share_a_machine_only_if_there_is_room() {
        let mut small = half(training(None, &[(PC, 1.0)]));
        assert_eq!(plan(vec![small.clone(); 3]), [(PC, None), (PC, None), (PC, Some(1))]);

        // Enough processors or enough memory is not enough.
        for (cpus, gigabytes) in [(2, 5), (3, 4)] {
            let mut larger = small.clone();
            (larger.rest.cpus, larger.rest.memory) = (cpus, Size::gigabytes(gigabytes));
            assert_eq!(plan(vec![small.clone(), larger]), [(PC, None), (PC, Some(1))]);
        }

        // Two never share a GPU, but one that needs none may run next to them.
        let mut on_gpu = on_gpu(small.clone());
        assert_eq!(plan(vec![on_gpu.clone(), on_gpu.clone()]), [(PC, None), (PC, Some(1))]);
        assert_eq!(plan(vec![on_gpu.clone(), small.clone()]), [(PC, None), (PC, None)]);
        // It does not even wait for those that do, if there is room for all of them.
        (on_gpu.rest.cpus, small.rest.memory) = (1, Size::gigabytes(0));
        let jobs = vec![on_gpu.clone(), on_gpu, small];
        assert_eq!(plan(jobs), [(PC, None), (PC, Some(1)), (PC, None)]);
    }

    #[test]
    fn trainings_side_by_side_slow_each_other_down() {
        // On the pc, each of them takes 10 seconds alone.
        let training = half(training(Some(10.0), &[(PC, 10.0)]));
        assert_eq!(ends_of(vec![training.clone(); 2]), [10.0, 15.0]);
        // The first one is there only for a part of the time.
        let mut short = training.clone();
        short.rest.rounds_left = 2;
        assert_eq!(ends_of(vec![short, training.clone()]), [2.0, 11.0]);
        // Those that use the GPU do not need the processors.
        assert_eq!(ends_of(vec![on_gpu(training.clone()), training]), [10.0, 10.0]);
    }

    #[test]
    fn a_training_shares_a_machine_only_if_no_other_is_quicker_alone() {
        for (speed, places) in [(1.0, [LAPTOP, PC]), (1.4, [PC, LAPTOP]), (1.6, [PC, PC])] {
            let training = half(training(None, &[(LAPTOP, 1.0), (PC, speed)]));
            assert_eq!(plan(vec![training; 2]), places.map(|name| (name, None)), "{speed}");
        }
    }

    /// What we expect is never exact. A round that should be over by now may still take
    /// long, and this only matters to those that have no room beside it.
    #[test]
    fn a_job_waits_for_a_late_round_only_if_there_is_no_room() {
        // Each round takes a second there, and this one began a minute ago.
        let since = Some(Instant::now() - Duration::from_secs(60));
        for (is_small, waits_for) in [(true, None), (false, Some(2))] {
            let training = training(Some(1.0), &[(PC, 1.0)]);
            let training = if is_small { half(training) } else { training };
            let late = WholeJob { running_since: since, ..on(PC, training.clone()) };
            let comes_first = first(1, training.clone());
            assert_eq!(plan(vec![comes_first, late.clone()])[0], (PC, waits_for));

            // The same for one that comes later, if the late round is the last.
            let mut last = late;
            last.rest.rounds_left = 1;
            let places = plan(vec![last, training]);
            assert_eq!(places, [(PC, None), (PC, waits_for.map(|_| 1))]);
        }
    }

    /// Otherwise small ones could keep it waiting forever.
    #[test]
    fn nobody_overtakes_a_training_that_needs_much_room() {
        let large = training(None, &[(PC, 1.0)]);
        let mut small = large.clone();
        small.rest.cpus = 1;
        small.rest.memory = Size::gigabytes(1);
        let places = plan(vec![small.clone(), large, small]);
        assert_eq!(places, [(PC, None), (PC, Some(1)), (PC, Some(2))]);
    }

    #[test]
    fn a_training_that_is_unknown_counts_as_much_as_the_others() {
        // The first takes 10 seconds on the pc, and so does the second, as far as we
        // know. The third waits for both, unless the laptop does it in 15 seconds.
        let speeds = [(LAPTOP, 1.0), (PC, 10.0)];
        for (work, goes_to) in [(1.5, (LAPTOP, None)), (2.5, (PC, Some(2)))] {
            let jobs = [Some(10.0), None, Some(work)].map(|work| training(work, &speeds));
            assert_eq!(plan(jobs.to_vec()), [(PC, None), (PC, Some(1)), goes_to], "{work}");
        }
    }

    #[test]
    fn a_training_moves_only_if_the_rest_takes_less_than_half_the_time() {
        for (speed, goes_to) in [(1.9, LAPTOP), (2.1, PC)] {
            let begun = on(LAPTOP, training(None, &[(LAPTOP, 1.0), (PC, speed)]));
            assert_eq!(plan(vec![begun]), [(goes_to, None)], "{speed}");
        }
        // In the middle of a round it never does.
        let running = running_on(LAPTOP, training(None, &[(LAPTOP, 1.0), (PC, 100.0)]));
        assert_eq!(plan(vec![running]), [(LAPTOP, None)]);
    }

    #[test]
    fn a_training_is_nowhere_while_it_waits_or_moves() {
        let homes = |jobs: Vec<WholeJob>| {
            let jobs = numbered(jobs);
            let places = Plan::of(&jobs, someone(LAPTOP)).places;
            let table = Table { jobs, places };
            table.jobs.keys().map(|number| table.home_of(*number)).collect::<Vec<_>>()
        };
        let here = on(PC, training(None, &[(LAPTOP, 1.0), (PC, 1.0)]));
        // There was room for two of them, but there is only for one now.
        assert_eq!(homes(vec![here.clone(), here]), [Some(someone(PC)), None]);
        let moving = on(LAPTOP, training(None, &[(LAPTOP, 1.0), (PC, 9.0)]));
        let new = training(None, &[(TABLET, 1.0)]);
        assert_eq!(homes(vec![moving, new]), [None, None]);
    }

    #[test]
    fn waiting_for_another_training_counts_too() {
        let speeds = [(LAPTOP, 1.0), (PC, 5.0)];
        // The pc needs 20 seconds for each of them, and the laptop 100.
        let (begun, on_the_pc) = (training(Some(10.0), &speeds), training(Some(10.0), &speeds));
        let jobs = vec![on(LAPTOP, begun.clone()), running_on(PC, on_the_pc)];
        assert_eq!(plan(jobs), [(PC, Some(2)), (PC, None)]);
        // The one on the pc takes longer, so it is better to stay.
        let longer = running_on(PC, training(Some(20.0), &speeds));
        assert_eq!(plan(vec![on(LAPTOP, begun), longer]), [(LAPTOP, None), (PC, None)]);
    }

    #[test]
    fn a_round_that_is_running_waits_for_nobody() {
        // Its owner lent more when the second one has started.
        let training = running_on(PC, training(None, &[(PC, 1.0)]));
        assert_eq!(plan(vec![training.clone(), training]), [(PC, None), (PC, None)]);
    }

    /// Not even one that was sent earlier.
    #[test]
    fn nobody_takes_the_machine_of_a_training_that_has_begun() {
        let training = training(None, &[(PC, 1.0)]);
        for begun in [on(PC, training.clone()), running_on(PC, training.clone())] {
            assert_eq!(plan(vec![training.clone(), begun]), [(PC, Some(2)), (PC, None)]);
        }
    }

    #[test]
    fn a_training_whose_machine_is_gone_goes_elsewhere() {
        let left_alone = on(TABLET, training(None, &[(LAPTOP, 1.0), (PC, 1.5)]));
        assert_eq!(plan(vec![left_alone]), [(PC, None)]);
        assert_eq!(plan(vec![on(TABLET, training(None, &[]))]), []);
    }

    #[test]
    fn a_round_that_has_gone_wrong_is_tried_elsewhere_unless_this_means_waiting() {
        let speeds = [(LAPTOP, 1.0), (PC, 20.0)];
        let mut unlucky = on(PC, training(None, &speeds));
        unlucky.rest.choices.get_mut(&someone(PC)).unwrap().has_failed = true;
        assert_eq!(plan(vec![unlucky.clone()]), [(LAPTOP, None)]);

        let other = running_on(LAPTOP, training(None, &speeds));
        assert_eq!(plan(vec![unlucky, other]), [(PC, None), (LAPTOP, None)]);
    }

    #[test]
    fn a_machine_that_others_use_counts_only_for_our_part() {
        for (share, goes_to) in [(1.0, PC), (0.5, PC), (0.2, LAPTOP), (0.0, LAPTOP)] {
            let mut job = training(None, &[(LAPTOP, 1.0), (PC, 4.0)]);
            let choice = job.rest.choices.get_mut(&someone(PC)).unwrap();
            choice.offer.as_mut().unwrap().share = share;
            assert_eq!(plan(vec![job]), [(goes_to, None)], "{share}");
        }
    }

    #[test]
    fn a_machine_that_cannot_say_what_it_could_do_comes_last() {
        let mut job = training(None, &[(LAPTOP, 0.001), (PC, 1.0), (TABLET, 1.0)]);
        let choices = &mut job.rest.choices;
        [PC, TABLET].iter().for_each(|old| choices.get_mut(&someone(*old)).unwrap().offer = None);
        assert_eq!(plan(vec![job.clone()]), [(LAPTOP, None)]);

        job.rest.choices.remove(&someone(LAPTOP));
        let places = plan(vec![job.clone(), job.clone(), job]);
        assert_ne!(places[0].0, places[1].0, "each of them gets one: {places:?}");
        assert!(places[0].1.is_none() && places[1].1.is_none(), "{places:?}");
        assert!(places[2].1.is_some(), "nobody knows if there is room for two: {places:?}");
    }

    #[test]
    fn files_that_travel_slowly_make_a_fast_machine_worse() {
        let with_line = |to_begin, per_round| {
            let mut job = training(Some(10.0), &[(LAPTOP, 1.0), (PC, 10.0)]);
            let pc = job.rest.choices.get_mut(&someone(PC)).unwrap();
            (pc.seconds_to_begin, pc.seconds_per_round) = (to_begin, per_round);
            plan(vec![job])[0].0
        };
        // Without them, the pc needs 10 seconds and the laptop 100.
        assert_eq!(with_line(80.0, 0.0), PC);
        assert_eq!(with_line(95.0, 0.0), LAPTOP);
        assert_eq!(with_line(0.0, 8.0), PC);
        assert_eq!(with_line(0.0, 9.5), LAPTOP);
    }

    #[test]
    fn what_a_round_has_really_taken_somewhere_counts_most() {
        let mut job = training(Some(10.0), &[(LAPTOP, 1.0), (PC, 10.0)]);
        // It should be ten times faster, and for this job it is not.
        job.rest.choices.get_mut(&someone(PC)).unwrap().work = Some(110.0);
        assert_eq!(plan(vec![job]), [(LAPTOP, None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_part_of_a_round_that_is_over_no_longer_counts() {
        let job = running_on(PC, training(Some(10.0), &[(PC, 1.0)]));
        assert_eq!(end_of(job.clone()), 100.0);
        advance(Duration::from_secs(4)).await;
        assert_eq!(end_of(job.clone()), 96.0);
        // This round should be over by now, so it may end at any moment.
        advance(Duration::from_secs(60)).await;
        assert_eq!(end_of(job.clone()), 90.0);
        let last_round = WholeJob { rest: Rest { rounds_left: 1, ..job.rest.clone() }, ..job };
        assert_eq!(end_of(last_round), 0.0);
    }

    /// A machine, the job that has to end there first, and when ours would end.
    type SeenPlace = (u8, Option<u32>, f64);

    /// What our owner sees of a job with this number while the others are under way, and
    /// the machine that it would choose.
    fn places_of(
        number: u32,
        job: &WholeJob,
        others: &[(u32, &WholeJob)],
    ) -> (Vec<SeenPlace>, Option<u8>) {
        let (dispatcher, us) = (Dispatcher::default(), someone(LAPTOP));
        for (number, other) in others {
            dispatcher.update(*number, Some((*other).clone()), us);
        }
        let (places, choice) = dispatcher.places_for(number, job.precedence, job.rest.clone(), us);
        let number_of = |machine| (0..9).find(|number| someone(*number) == machine).unwrap();
        let seen =
            |place: &Place| (number_of(place.machine), place.after.map(number_in), place.end());
        (places.iter().map(seen).collect(), choice.map(number_of))
    }

    #[test]
    fn an_owner_sees_every_place_that_a_training_could_get() {
        // The pc needs 10 seconds for it, and the laptop 100.
        let job = training(Some(10.0), &[(LAPTOP, 1.0), (PC, 10.0)]);
        let free = (vec![(PC, None, 10.0), (LAPTOP, None, 100.0)], Some(PC));
        assert_eq!(places_of(1, &job, &[]), free);
        assert_eq!(places_of(1, &job, &[(2, &job)]), free, "the other one comes later");
        let second = (vec![(PC, Some(1), 20.0), (LAPTOP, None, 100.0)], Some(PC));
        assert_eq!(places_of(2, &job, &[(1, &job)]), second);
        let mut asking = job.clone();
        asking.rest.is_asking = true;
        assert_eq!(places_of(2, &job, &[(1, &asking)]), second);

        // Whatever has begun comes first, even if it was sent later.
        let slow = on(PC, training(Some(200.0), &[(PC, 10.0)]));
        let behind = (vec![(LAPTOP, None, 100.0), (PC, Some(2), 210.0)], Some(LAPTOP));
        assert_eq!(places_of(1, &job, &[(2, &slow)]), behind);
        assert_eq!(places_of(1, &training(None, &[]), &[]), (vec![], None));
    }

    #[test]
    fn a_training_that_is_here_would_choose_as_between_two_rounds() {
        for (speed, goes_to) in [(1.9, LAPTOP), (2.1, PC)] {
            let begun = running_on(LAPTOP, training(None, &[(LAPTOP, 1.0), (PC, speed)]));
            let (places, choice) = places_of(1, &begun, &[(1, &begun)]);
            assert!(places.iter().all(|(_, after, _)| after.is_none()), "{places:?}");
            assert_eq!((places[0].0, choice), (PC, Some(goes_to)), "{speed}");
        }
    }

    #[test]
    fn nobody_knows_when_a_training_starts_if_the_one_before_is_unknown() {
        for (before, now) in [(None, None), (None, Some(1.0)), (Some(1.0), None)] {
            let jobs = [before, now].map(|work| training(work, &[(PC, 1.0)]));
            let jobs = numbered(jobs.to_vec());
            let places = Plan::of(&jobs, someone(LAPTOP)).places;
            assert_eq!([1, 2].map(|job| places[&job].is_known), [before.is_some(), false]);
        }
    }

    #[test]
    fn whoever_is_still_asking_keeps_those_after_it_waiting() {
        let ready = training(None, &[(LAPTOP, 1.0), (PC, 2.0)]);
        let mut asking = ready.clone();
        asking.rest.is_asking = true;
        assert_eq!(plan(vec![ready.clone(), asking.clone(), ready.clone()]), [(PC, None)]);
        // But what has begun does not wait for anyone.
        let begun = on(PC, ready);
        assert_eq!(plan(vec![asking, begun]), [(PC, None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_comes_first_waits_only_for_the_round_that_is_running() {
        // Each round takes 10 seconds.
        let training = training(Some(10.0), &[(PC, 1.0)]);
        let jobs = vec![running_on(PC, training.clone()), training.clone(), first(1, training)];
        assert_eq!(plan(jobs.clone()), [(PC, None), (PC, Some(1)), (PC, Some(1))]);
        let numbered = numbered(jobs.clone());
        let places = Plan::of(&numbered, someone(LAPTOP)).places;
        assert_eq!(places[&2].after, Some(Before::Job(1)));
        assert_eq!(places[&3].after, Some(Before::RoundOf(1)));
        // The one that is running stops for 100 seconds after this round.
        assert_eq!(ends_of(jobs), [200.0, 300.0, 110.0]);
    }

    #[test]
    fn whoever_gives_way_goes_on_there_unless_it_ends_much_earlier_elsewhere() {
        // On the pc it takes 10 seconds, after the 10 of the one that comes first.
        for (seconds, goes_to) in [(11.0, (PC, Some(2))), (9.0, (LAPTOP, None))] {
            let speeds = [(LAPTOP, 100.0 / seconds), (PC, 10.0)];
            let gives_way = on(PC, training(Some(10.0), &speeds));
            let comes_first = first(1, training(Some(10.0), &[(PC, 10.0)]));
            let places = plan(vec![gives_way.clone(), comes_first.clone()]);
            assert_eq!(places, [goes_to, (PC, None)], "{seconds}");
            // It never leaves in the middle of a round.
            let running = WholeJob { running_since: Some(Instant::now()), ..gives_way };
            assert_eq!(plan(vec![running, comes_first]), [(PC, None), (PC, Some(1))]);
        }
    }

    #[test]
    fn whoever_comes_first_stops_nobody_if_there_is_room_for_both() {
        let small = half(training(Some(10.0), &[(PC, 1.0)]));
        let running = running_on(PC, small.clone());
        assert_eq!(plan(vec![running.clone(), first(1, small.clone())]), [(PC, None); 2]);
        // With three of them, only the last one has to stop.
        let jobs = vec![running.clone(), running, first(1, small)];
        assert_eq!(plan(jobs), [(PC, None), (PC, None), (PC, Some(1))]);
    }

    #[test]
    fn the_last_one_that_was_put_first_comes_before_all_others() {
        let training = training(None, &[(PC, 1.0)]);
        let jobs = [0, 1, 1, 2].map(|precedence| first(precedence, training.clone()));
        let after = [Some(3), Some(4), Some(2), None].map(|after| (PC, after));
        assert_eq!(plan(jobs.to_vec()), after);
    }

    #[test]
    fn whoever_comes_first_chooses_before_anyone_else_goes_on() {
        let training = training(None, &[(LAPTOP, 1.0), (PC, 2.0)]);
        let mut asking = first(1, training.clone());
        asking.rest.is_asking = true;
        let begun = on(PC, training.clone());
        assert_eq!(plan(vec![begun, training.clone(), asking.clone()]), []);
        // Nobody interrupts a round.
        assert_eq!(plan(vec![running_on(PC, training), asking]), [(PC, None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_owner_sees_what_changes_if_a_training_comes_first() {
        // The pc needs 10 seconds for it, and the laptop 100.
        let job = training(Some(10.0), &[(LAPTOP, 1.0), (PC, 10.0)]);
        // But now the pc is busy for 200, and for 20 with this round. Another job is about
        // to start on the laptop, where it needs 50.
        let long = running_on(PC, training(Some(200.0), &[(PC, 10.0)]));
        let other = training(Some(5.0), &[(LAPTOP, 1.0)]);
        let others = [(1, &long), (2, &other)];
        let last = vec![(LAPTOP, Some(2), 150.0), (PC, Some(1), 210.0)];
        assert_eq!(places_of(3, &job, &others), (last, Some(LAPTOP)));
        let after_a_round = vec![(PC, Some(1), 30.0), (LAPTOP, None, 100.0)];
        assert_eq!(places_of(3, &first(1, job), &others), (after_a_round, Some(PC)));
    }
}
