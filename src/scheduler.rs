//! Runs the units of a job on the machines that are available.
//!
//! The scheduler hands out the units of a round to the workers that are ready,
//! makes sure that what comes back is right, and pays for it. If it is dropped,
//! everything it started stops, on every machine.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

use crate::audit::{self, Audit, Opinion, Verdict};
use crate::dispatcher::{Choice, Place, Rest, Seat};
use crate::entrusting::{self, Entrusting};
use crate::errands::Instructions;
use crate::forecast::{self, Rounds};
use crate::job::{Work, WorkUnit};
use crate::jobs::Job;
use crate::net::{self, NodeId};
use crate::node::Node;
use crate::offers::{self, Offer};
use crate::quantity::Alone;
use crate::reduce::{self, Outline};
use crate::rehearsal::{Rehearsal, program_of};
use crate::reporter::Reporter;
use crate::requester::{Answer, Delivery, Failure, GrantedTurn, News};
use crate::round::{Round, Run};
use crate::runner::MachineInfo;
use crate::saving::ResultsFolder;
use crate::store::{FileHash, Store};
use crate::tally::Tally;
use crate::team::Team;
use crate::text::printable;
use crate::units::Units;
use crate::verify;

/// Machines that are free answer in this time. At the start of a round we wait
/// for all of them, so that the fastest go first.
const TIME_TO_ANSWER: Duration = Duration::from_millis(300);
/// Even a machine that is busy says at once what it could do. After this time, the
/// others no longer wait for one that has probably just left.
const TIME_TO_OFFER: Duration = Duration::from_secs(3);
/// A unit that fails this many times stops the job, unless the fault seems to be
/// of a machine.
const MOST_FAILURES: usize = 2;
/// If nothing happens for this long, we say what we are waiting for.
const TIME_TO_EXPLAIN: Duration = Duration::from_secs(5);

pub struct Scheduler {
    node: Arc<Node>,
    job: Arc<Job>,
    pub results: ResultsFolder,
    pub tally: Tally,
    team: Team,
    /// Only a whole job uses it, to find out where it goes.
    seat: Seat,
    /// Only a whole job uses it too, if it has to wait for its turn elsewhere.
    entrusting: Entrusting,
    /// Looks for mistakes while the job waits for its first turn.
    rehearsal: Rehearsal,
    /// Reports when our owner chooses other machines.
    choices: watch::Receiver<BTreeSet<NodeId>>,
    /// The units that each machine has got so far. If the next round gives it the
    /// same ones, it already has their part of the data.
    known_units: BTreeMap<NodeId, BTreeSet<u32>>,
    /// Whether repeating units helps to find who is wrong. It does not if the
    /// job gives a different result every time.
    repeating_helps: bool,
    /// How long the last unit of each machine took, from its turn to its results.
    times: BTreeMap<NodeId, Duration>,
    /// How long the rounds have taken since the job was sent or resumed, or since it is
    /// on the machine that has it now. Missing until the first unit starts.
    rounds: Option<Rounds>,
    /// Nothing is happening, and we have already said why.
    has_explained: bool,
}

/// How a round ends here.
pub enum RoundEnd {
    /// This is what its units gave back, in order.
    Done(Vec<Opinion>),
    /// The machine that keeps the training may have gone on without us, so nobody else
    /// should do the round before we know. If it was running, this is our report so far.
    AskKeeper(Option<Reporter>),
}

/// The round that is under way. Dropping it stops the units still running.
struct CurrentRound {
    units: Units,
    round: Round,
    audit: Audit,
    /// Workers that are ready for a unit.
    granted: Vec<GrantedTurn>,
    runs: JoinSet<Result<EndOfRun>>,
    unpaid: Vec<Unpaid>,
    started: Instant,
    /// When the last unit ended.
    last_end: Instant,
    /// Whether it has a single unit, which goes to one place.
    is_whole: bool,
    /// Where this is, if anyone can run it.
    place: Option<Place>,
    /// Since when no other whole job comes first there.
    free_since: Instant,
    /// The machines that have other whole jobs of ours to do.
    busy: BTreeSet<NodeId>,
    /// Where the round has gone wrong, whoever is to blame.
    failed_on: BTreeSet<NodeId>,
    /// The report on a run that goes on out of our sight.
    halfway: Option<Reporter>,
}

struct EndOfRun {
    turn: GrantedTurn,
    unit: u32,
    /// Missing if our owner has chosen other machines before the unit was done.
    result: Option<Result<Delivery, Failure>>,
    reporter: Reporter,
}

/// A worker whose results are good, as far as we know.
struct Unpaid {
    turn: GrantedTurn,
    unit: u32,
    work: f64,
}

impl Scheduler {
    pub fn new(node: Arc<Node>, job: Arc<Job>, results: ResultsFolder) -> Scheduler {
        Scheduler {
            tally: Tally::new(node.clone(), job.clone()),
            team: Team::new(node.clone(), job.clone()),
            seat: Seat::new(node.clone(), job.clone()),
            entrusting: Entrusting::new(node.clone(), job.clone()),
            rehearsal: Rehearsal::new(node.clone(), job.clone()),
            choices: job.choices(),
            results,
            known_units: BTreeMap::new(),
            repeating_helps: true,
            times: BTreeMap::new(),
            rounds: None,
            has_explained: false,
            node,
            job,
        }
    }

    /// Runs the units of a round, except those that are already `done_by`
    /// someone, and saves their results.
    pub async fn run_round(
        &mut self,
        units: Units,
        done_by: &BTreeMap<u32, NodeId>,
    ) -> Result<RoundEnd> {
        // These units may bring more files than those of the round before. So a turn
        // that we asked for then is of no use now.
        self.team.stop_waiting_for_turns();
        let mut current = CurrentRound {
            round: Round::new(units.count(), done_by),
            units,
            audit: Audit::new(self.node.id, self.job.manifest.verify.tolerance.is_some()),
            granted: Vec::new(),
            runs: JoinSet::new(),
            unpaid: Vec::new(),
            started: Instant::now(),
            last_end: Instant::now(),
            is_whole: self.job.manifest.is_whole(),
            place: None,
            free_since: Instant::now(),
            busy: BTreeSet::new(),
            failed_on: BTreeSet::new(),
            halfway: None,
        };
        while !self.is_finished(&current) {
            if self.must_ask_keeper(&current) {
                return Ok(RoundEnd::AskKeeper(current.halfway));
            }
            if current.is_whole {
                self.find_a_place(&mut current);
                let worker = self.where_it_waits(&current);
                self.entrusting.wait_on(worker, &current.units, &self.results)?;
            }
            let is_waiting = done_by.is_empty()
                && self.has_only_waited(&current)
                && !self.is_about_to_run_here(&current);
            self.rehearsal.follow(is_waiting, &current.units)?;
            let can_help = |worker, machine: Option<&_>| current.has_work_for(worker, machine);
            self.team.ask_for_turns(current.units.needs(), can_help);
            self.explain_the_wait(&current);
            self.wait_for_something(&mut current).await?;
            // It may have left just now, and then this round is not for anyone else yet.
            if self.must_ask_keeper(&current) {
                continue;
            }
            self.hand_out_units(&mut current)?;
            self.settle(&mut current).await?;
            self.job.progress.show_units(current.units.round(), current.round.states());
            if !self.job.manifest.has_rounds() {
                self.job.progress.show_expected_end(self.expected_end(&current));
            }
        }

        for (unit, opinions) in current.audit.disputes() {
            let (label, names) = (self.describe(unit, &current), self.names_of(opinions));
            self.tell(format!("{label}: {names} disagree, and nobody can say who is right"));
            self.repeating_helps = false;
        }
        // It is too late for more opinions, so what we have is final.
        current.audit = Audit::new(self.node.id, false);
        self.settle(&mut current).await?;
        Ok(RoundEnd::Done(current.round.into_opinions()))
    }

    /// Whether every unit has a result, and nobody is giving a second opinion
    /// or could start right now.
    fn is_finished(&self, current: &CurrentRound) -> bool {
        let is_too_late = Instant::now() >= current.last_end + TIME_TO_ANSWER;
        let can_repeat = |worker, machine: Option<&_>| current.can_repeat(worker, machine);
        current.round.is_over()
            && !current.audit.is_under_way()
            && (is_too_late || !self.team.can_anyone_help(can_repeat))
    }

    /// Whether the machine that keeps the training may have done more than we know, and has
    /// to be asked before the round goes to anyone.
    fn must_ask_keeper(&self, current: &CurrentRound) -> bool {
        let (keepers, network) = (&self.node.jobs.keepers, &self.node.network);
        let Some(keeper) = keepers.ahead_with(self.job.number, network) else { return false };
        // We hear about its run soon, even if only that it is out of reach. And if another
        // machine is repeating it, that one may as well come to the end.
        let is_running = current.round.runs().next().is_some();
        let is_expected = !keeper.is_given_up || network.connected().contains(&keeper.worker);
        // The same goes for a training that is on its way there.
        let is_under_way = is_running || self.entrusting.is_sending();
        !current.round.is_over() && !is_under_way && is_expected
    }

    /// Whether nobody has run any of it since it was sent, or is about to.
    fn has_only_waited(&self, current: &CurrentRound) -> bool {
        self.rounds.is_none() && current.units.round() == 0 && current.is_idle()
    }

    /// Whether the job runs on this machine as soon as there is room. Then a rehearsal would
    /// only be in its way.
    fn is_about_to_run_here(&self, current: &CurrentRound) -> bool {
        match &current.place {
            Some(place) => place.machine == self.node.id && !current.has_to_wait(),
            None => !current.is_whole && self.team.is_welcome(self.node.id),
        }
    }

    /// The machine where a whole job waits for its turn, if it could go on there without us,
    /// and does not have all that it needs yet.
    fn where_it_waits(&self, current: &CurrentRound) -> Option<NodeId> {
        let machine = current.place.as_ref()?.machine;
        let can_go_on = matches!(self.node.network.time_alone_on(machine), Some(Alone::For(_)));
        let keeper = self.node.jobs.keepers.of(self.job.number);
        let is_there = keeper.is_some_and(|keeper| keeper.worker == machine && keeper.is_ready);
        let is_wanted = machine != self.node.id && can_go_on && !is_there;
        (is_wanted && current.is_idle()).then_some(machine)
    }

    /// Finds out where a whole job goes now, and lets the others know how it is doing.
    fn find_a_place(&mut self, current: &mut CurrentRound) {
        if let Some(run) = current.round.run_of(0) {
            if self.seat.has_started_on(run.worker, run.since) {
                // How long the rounds took elsewhere says nothing about this machine.
                self.rounds = Some(Rounds::since(run.since));
                self.job.progress.show_expected_end(None);
            }
        } else if !current.round.is_over() {
            self.team.ask_for_offers(current.units.needs());
            let choice = |(worker, offer): (NodeId, &Offer)| {
                let has_failed = current.failed_on.contains(&worker);
                (worker, Choice { has_failed, ..self.choice_of(worker, offer, &current.units) })
            };
            let choices = self.team.offers().map(choice).collect();
            let rest = self.what_is_left(&current.units, choices);
            self.seat.look_for_a_place(Rest { is_asking: self.is_asking(current), ..rest });
        }
        let had_to_wait = current.has_to_wait();
        (current.place, current.busy) = self.seat.place();
        if had_to_wait && !current.has_to_wait() {
            current.free_since = Instant::now();
        }
    }

    /// A machine goes on with a whole job without us, and we are about to hear how far it
    /// has got. Lets our other jobs know that it is there, before they choose a place.
    pub async fn take_seat_on(&mut self, worker: NodeId, units: &Units) {
        let answer = offers::ask(&self.node, worker, units.needs()).await;
        let Ok(Answer::Yes(offer)) = answer else { return };
        self.known_units.entry(worker).or_default().insert(0);
        let choice = self.choice_of(worker, &offer, units);
        self.seat.look_for_a_place(self.what_is_left(units, BTreeMap::from([(worker, choice)])));
        self.seat.has_started_on(worker, Instant::now());
    }

    /// That machine has not begun with the job.
    pub fn give_up_seat(&self) {
        self.seat.give_up();
    }

    /// What is left of a whole job, for whoever decides where it goes.
    fn what_is_left(&self, units: &Units, choices: BTreeMap<NodeId, Choice>) -> Rest {
        let (rounds, limits) = (self.job.manifest.rounds(), &units.needs().limits);
        Rest {
            is_asking: false,
            cpus: limits.cpus,
            memory: limits.memory,
            rounds,
            rounds_left: rounds - units.round(),
            work: self.tally.experience.usual_work(self.node.id),
            choices,
        }
    }

    /// What it would take to do the rest of a whole job on this machine.
    fn choice_of(&self, worker: NodeId, offer: &Offer, units: &Units) -> Choice {
        let (state, the_others) = units.sizes();
        let line = self.node.network.traffic_with(worker).line();
        let has_files = self.known_units.get(&worker).is_some_and(|units| !units.is_empty());
        let files = if has_files { 0 } else { the_others };
        self.tally.experience.expect_of(worker, offer.clone(), line, state, files)
    }

    /// Whether a whole job has to hear from some machines before it can choose.
    fn is_asking(&self, current: &CurrentRound) -> bool {
        let is_early = Instant::now() < current.last_end + TIME_TO_OFFER;
        current.is_whole && is_early && self.team.is_waiting_for_offers()
    }

    /// Whether a whole job has nowhere to go yet, but is about to know. It has to hear
    /// from some machines, or to wait for the choice of a job that was sent earlier.
    fn is_choosing(&self, current: &CurrentRound) -> bool {
        let has_choices = self.team.offers().next().is_some();
        let has_no_place = current.is_whole && current.place.is_none();
        has_no_place && (has_choices || self.is_asking(current))
    }

    /// Whether nothing is happening, and our owner does not know why.
    fn must_explain(&self, current: &CurrentRound) -> bool {
        // If it comes after another job, the seat has already said so.
        let is_known = self.has_explained || current.has_to_wait() || self.is_choosing(current);
        !is_known && current.is_idle()
    }

    /// Says why nothing is happening, once every time it stops.
    fn explain_the_wait(&mut self, current: &CurrentRound) {
        if !self.must_explain(current) {
            return;
        }
        let asked = self.team.names_of_those_asked().join(" and ");
        if asked.is_empty() {
            // The job waits instead of failing: a node that can run it may still arrive.
            self.tell(match self.node.names_of(&self.job.only_on()).as_slice() {
                [] => "waiting for a node that can run this job".into(),
                names => format!("waiting for {}: this job runs only there", names.join(" or ")),
            });
        } else if Instant::now() >= current.time_to_explain() {
            self.tell(format!("waiting for our turn on {asked}"));
        } else {
            return;
        }
        self.has_explained = true;
        self.job.progress.show_expected_end(None);
    }

    /// When all units are going to be done, if anyone can tell.
    fn expected_end(&self, current: &CurrentRound) -> Option<Instant> {
        let place =
            |run: &Run| Some(forecast::Place { since: run.since, time: self.time_on(run)? });
        let places: Option<Vec<_>> = current.round.runs().map(place).collect();
        forecast::end_of_units(&places?, current.round.units_to_do())
    }

    /// How long a unit takes on the machine that is running this one: as long as the
    /// last one there, or else what its speed makes us expect.
    fn time_on(&self, run: &Run) -> Option<Duration> {
        let by_speed = || {
            let work = Some(self.tally.price()).filter(|work| *work > 0.0)?;
            // It says by itself how fast it is, and that may be absurd.
            let time = Duration::try_from_secs_f64(work / run.speed).unwrap_or(Duration::MAX);
            Some(time.min(self.job.manifest.limits.timeout.as_duration()))
        };
        self.times.get(&run.worker).copied().or_else(by_speed)
    }

    /// Waits for a turn, for the end of a unit, or for the time to go on.
    async fn wait_for_something(&mut self, current: &mut CurrentRound) -> Result<()> {
        let is_holding_turns = !current.granted.is_empty();
        let may_be_finished = current.round.is_over() && !current.audit.is_under_way();
        let must_explain = self.must_explain(current);
        let time_to_explain = current.time_to_explain();
        let is_asking = self.is_asking(current);
        tokio::select! {
            turn = self.team.wait_for_turn(self.tally.price()) => current.granted.extend(turn?),
            Some(end) = current.runs.join_next() => {
                current.last_end = Instant::now();
                self.handle_end(end??, current).await?;
            }
            Ok(()) = self.choices.changed() => {
                self.team.choose_again();
                self.has_explained = false;
                // All that may work on the job now have time to say what they could do.
                current.last_end = Instant::now();
            }
            () = self.seat.wait_for_changes(), if current.is_whole => {}
            arrived = self.entrusting.wait_for_news(), if current.is_whole => {
                if let Some(worker) = arrived? {
                    self.known_units.entry(worker).or_default().insert(0);
                }
            }
            result = self.rehearsal.wait_for_news() => result?,
            () = sleep_until(current.last_end + TIME_TO_OFFER), if is_asking => {}
            () = sleep_until(current.started + TIME_TO_ANSWER), if is_holding_turns => {}
            () = sleep_until(current.last_end + TIME_TO_ANSWER), if may_be_finished => {}
            () = sleep_until(time_to_explain), if must_explain => {}
        }
        Ok(())
    }

    /// Gives units to the workers that are ready, always the next one to whoever would
    /// be the first to finish it. Turns that are not needed are dropped, which frees the
    /// worker.
    fn hand_out_units(&mut self, current: &mut CurrentRound) -> Result<()> {
        let is_early = Instant::now() < current.started + TIME_TO_ANSWER;
        if is_early && self.team.is_waiting_for_turns() {
            return Ok(());
        }
        let mut turns = std::mem::take(&mut current.granted);
        turns.retain(|turn| self.team.is_welcome(turn.worker));
        let speed_of = |turn: &GrantedTurn| (turn.worker, turn.machine.speed);
        while let Some(next) = current.round.fastest_of(turns.iter().map(speed_of)) {
            let turn = turns.remove(next);
            let (worker, speed) = speed_of(&turn);
            let known = self.known_units.entry(worker).or_default();
            // Second opinions come first: the sooner a liar is found, the less
            // there is to do again.
            if current.may_be_repeated_on(worker)
                && let Some(unit) = current.audit.hand_out(worker, &turn.machine)
            {
                current.round.is_repeated_by(unit, worker, speed);
                let unit = current.units.unit(unit);
                self.start(unit, turn, "repeating it, to compare the results", current);
            } else if current.may_start_on(worker)
                && let Some(unit) = current.round.hand_out(worker, speed, known)
            {
                let repeat = self.should_be_repeated(worker);
                current.audit.first_run(unit, worker, &turn.machine, repeat);
                let errand = self.entrust_to(worker, current)?;
                let unit = WorkUnit { errand, ..current.units.unit(unit) };
                self.start(unit, turn, "started", current);
            }
        }
        Ok(())
    }

    /// Whoever starts a round of a whole job keeps it from now on. Returns how it goes
    /// on without us. If it does not, because it is this node itself or its owner does not
    /// want this, nobody keeps the training.
    fn entrust_to(&self, worker: NodeId, current: &CurrentRound) -> Result<Option<Instructions>> {
        let (keepers, job) = (&self.node.jobs.keepers, self.job.number);
        // If it has not told us yet, we expect the best of it: at worst, it does not follow
        // the instructions.
        let can_go_on = self.node.network.time_alone_on(worker) != Some(Alone::Never);
        let is_possible = current.is_whole && worker != self.node.id && can_go_on;
        if !is_possible {
            keepers.dismiss(job)?;
            return Ok(None);
        }
        keepers.entrust(job, worker, current.units.name())?;
        entrusting::instructions_for(&self.node, &self.job, &self.results).map(Some)
    }

    /// If this machine keeps the training, it no longer does.
    fn take_away_from(&self, worker: NodeId) -> Result<()> {
        let (keepers, job) = (&self.node.jobs.keepers, self.job.number);
        let is_keeper = keepers.of(job).is_some_and(|keeper| keeper.worker == worker);
        if is_keeper { keepers.dismiss(job) } else { Ok(()) }
    }

    /// Decides whether someone else will repeat the unit that this worker is
    /// about to run. The worker never gets to know.
    fn should_be_repeated(&self, worker: NodeId) -> bool {
        let confirmed = self.node.ledger.history(worker).unwrap_or_default().confirmed;
        let chance = verify::chance_of_repeating(confirmed, self.job.manifest.verify.replicate);
        // If our owner has chosen a single machine, nobody else may run it.
        let is_possible = worker != self.node.id && self.job.only_on().len() != 1;
        is_possible && self.repeating_helps && rand::random::<f64>() < chance
    }

    /// Gives a unit to a worker. `what` is the news once the unit has started.
    fn start(
        &mut self,
        unit: WorkUnit,
        turn: GrantedTurn,
        what: &'static str,
        current: &mut CurrentRound,
    ) {
        self.has_explained = false;
        self.rounds.get_or_insert_with(|| Rounds::since(Instant::now()));
        self.known_units.entry(turn.worker).or_default().insert(unit.unit);
        let (node, job) = (self.node.clone(), self.job.clone());
        let machine = (turn.worker, turn.machine.device);
        let reporter = Reporter::new(&node, job.clone(), (unit.round, unit.unit), machine, what);
        current.runs.spawn(run_and_check(node, job, turn, unit, reporter));
    }

    async fn handle_end(&mut self, end: EndOfRun, current: &mut CurrentRound) -> Result<()> {
        let EndOfRun { turn, unit, result, reporter } = end;
        let worker = turn.worker;
        if self.team.is_liar(worker) {
            // Its units already belong to others.
            return Ok(());
        }
        let delivery = match result {
            Some(Ok(delivery)) => delivery,
            Some(Err(Failure::Worker(error))) if self.goes_on_alone(worker, &error, current) => {
                self.lose_sight_of(worker, unit, current);
                current.halfway = Some(reporter);
                return Ok(());
            }
            Some(Err(failure)) => return self.handle_failure(turn, unit, failure, current).await,
            None => return self.give_to_others(unit, worker, current),
        };
        self.team.count_success(worker, delivery.work);
        if self.times.is_empty() {
            self.node.jobs.remember_program(program_of(&self.job, &current.units)?);
        }
        self.tally.count(worker, &delivery);
        self.times.insert(worker, turn.ready_since.elapsed());
        if worker != self.node.id {
            current.unpaid.push(Unpaid { turn, unit, work: delivery.work });
        }
        if current.is_whole {
            self.blame_those_that_failed(unit, worker, current);
        }
        let opinion = Opinion { worker, delivery };
        current.round.finished(unit, opinion.clone());
        if let Some(opinions) = current.audit.hear(unit, opinion) {
            self.compare(unit, opinions, current).await?;
        }
        self.look_for_misfits(current)
    }

    /// Whether this error only means that we no longer see how a machine goes on with the
    /// round. This does not matter if another one has done the round in the meantime.
    fn goes_on_alone(&self, worker: NodeId, error: &anyhow::Error, current: &CurrentRound) -> bool {
        let keeper = self.node.jobs.keepers.of(self.job.number);
        let is_keeper = keeper.is_some_and(|keeper| keeper.worker == worker && keeper.is_ready);
        is_keeper && !current.round.is_over() && net::is_out_of_reach(error)
    }

    fn lose_sight_of(&mut self, worker: NodeId, unit: u32, current: &mut CurrentRound) {
        let name = self.node.name_of(worker);
        self.tell(format!("{name} is out of reach, but it can go on with this job by itself"));
        self.node.jobs.keepers.lose_sight(self.job.number, worker);
        current.round.stopped(unit, worker);
        // Whoever is repeating the unit has nobody to agree with for now.
        current.audit.withdraw(unit, worker);
    }

    /// A worker has done what went wrong elsewhere, so it was the fault of the other
    /// machines. They must not get every round of a whole job only to fail again.
    fn blame_those_that_failed(&mut self, unit: u32, worker: NodeId, current: &CurrentRound) {
        let label = self.describe(unit, current);
        for other in current.round.failed_on(unit).iter().filter(|other| **other != worker) {
            let error = anyhow!("{label} went wrong there, and well elsewhere");
            self.team.count_failure(*other, current.started, &error);
        }
    }

    /// The states of a round are averaged, so they must all hold the same tensors.
    /// Units whose state does not are done again.
    fn look_for_misfits(&mut self, current: &mut CurrentRound) -> Result<()> {
        let states = current.round.states_to_average();
        for (unit, reason) in reduce::find_misfits(&states, self.node.id) {
            current.round.take_back(unit);
            self.try_again(unit, states[unit as usize].0, &reason, current)?;
        }
        Ok(())
    }

    /// Lets others do a unit that a worker has not done.
    async fn handle_failure(
        &mut self,
        turn: GrantedTurn,
        unit: u32,
        failure: Failure,
        current: &mut CurrentRound,
    ) -> Result<()> {
        let worker = turn.worker;
        let (label, name) = (self.describe(unit, current), self.node.name_of(worker));
        current.failed_on.insert(worker);
        match failure {
            Failure::Unit(reason) => {
                if current.round.failed(unit, worker) {
                    self.try_again(unit, worker, &reason, current)?;
                } else {
                    self.tell(format!("{name} cannot repeat {label}: {reason}"));
                }
            }
            Failure::Worker(error) => {
                self.tell(format!("{name} failed to do {label}: {error:#}"));
                self.team.count_failure(worker, turn.ready_since, &error);
                self.take_away_from(worker)?;
                // It may be gone, and then there is nobody to tell.
                let _ = turn.refuse_to_pay(format!("{error:#}")).await;
            }
            Failure::TakenBack => {
                self.tell(format!("{name} has stopped {label}: its owner has taken it back"));
                self.team.leave_alone(worker);
            }
            Failure::NoRoom => self.team.wait_for_room_on(worker),
        }
        current.round.stopped(unit, worker);
        current.audit.withdraw(unit, worker);
        Ok(())
    }

    /// Our owner has chosen other machines, so one of those gets this unit.
    fn give_to_others(
        &mut self,
        unit: u32,
        worker: NodeId,
        current: &mut CurrentRound,
    ) -> Result<()> {
        let (label, name) = (self.describe(unit, current), self.node.name_of(worker));
        self.tell(format!("{label} on {name}: stopped, because you want this job elsewhere"));
        current.round.stopped(unit, worker);
        current.audit.withdraw(unit, worker);
        self.take_away_from(worker)
    }

    /// Says that a unit went wrong on a worker, and is tried again. If it fails
    /// everywhere, the job stops.
    fn try_again(
        &mut self,
        unit: u32,
        worker: NodeId,
        reason: &str,
        current: &CurrentRound,
    ) -> Result<()> {
        let (label, name) = (self.describe(unit, current), self.node.name_of(worker));
        let failed_on = current.round.failed_on(unit);
        let has_failed_again = failed_on.len() >= MOST_FAILURES;
        // One machine cannot make the job of another fail, by mistake or on
        // purpose, as long as somebody else can try.
        let may_be_the_machine = worker != self.node.id
            && failed_on.iter().all(|other| *other == worker)
            && self.team.has_someone_besides(worker);
        ensure!(
            !has_failed_again || may_be_the_machine,
            "{label} failed again, on {name}: {reason}"
        );
        self.tell(format!("{label} failed on {name}, trying again: {reason}"));
        if has_failed_again {
            self.team.leave_out(worker, format!("{label} always fails there"), None);
        }
        Ok(())
    }

    /// Compares what several machines gave back for the same unit.
    async fn compare(
        &mut self,
        unit: u32,
        opinions: Vec<Opinion>,
        current: &mut CurrentRound,
    ) -> Result<()> {
        let us = self.node.id;
        let (label, names) = (self.describe(unit, current), self.names_of(&opinions));
        let ours = opinions.iter().find(|opinion| opinion.worker == us).cloned();
        let (tolerance, store) = (self.job.manifest.verify.tolerance, self.node.store.clone());
        let judge = move || audit::judge(&opinions, us, tolerance, &store);
        match tokio::task::spawn_blocking(judge).await?? {
            Verdict::Settled { right, wrong } => {
                current.audit.close(unit);
                current.round.confirm(unit, right[0].clone());
                for Opinion { worker, .. } in right.iter().filter(|right| right.worker != us) {
                    self.tally.count_confirmed(*worker)?;
                }
                for liar in wrong.into_iter().filter(|worker| *worker != us) {
                    self.expose(liar, &label, current).await?;
                }
            }
            Verdict::Disputed => {
                self.tell(format!(
                    "{label}: {names} got different results, so it runs once more to see who is \
                     wrong"
                ));
                // Until then, what we did ourselves is the best we have.
                if let Some(ours) = ours {
                    current.round.confirm(unit, ours);
                }
            }
            Verdict::NotRepeatable => {
                self.tell(format!(
                    "{label} gives a different result every time, so nobody can tell whether \
                     others compute this job honestly. Give its random choices a seed, and do not \
                     save times or dates"
                ));
                self.repeating_helps = false;
                current.audit = Audit::new(us, false);
            }
        }
        Ok(())
    }

    /// A worker gave a wrong result, so nothing else it did can be believed.
    async fn expose(
        &mut self,
        liar: NodeId,
        label: &str,
        current: &mut CurrentRound,
    ) -> Result<()> {
        self.team.exclude_liar(liar);
        self.take_away_from(liar)?;
        self.tally.leave_out(liar);
        self.node.ledger.record_wrong(liar)?;
        current.audit.forget(liar);
        let again = current.round.take_back_from(liar);
        for unit in &again {
            self.results.discard(current.units.round(), *unit)?;
        }
        let again = match again.len() {
            0 => String::new(),
            units => format!(", and others do {units} of its units again"),
        };
        self.tell(format!(
            "{} gave a wrong result for {label}: others agree on a different one. It gets nothing \
             more from this job{again}",
            self.node.name_of(liar)
        ));
        let theirs = current.unpaid.extract_if(.., |unpaid| unpaid.turn.worker == liar);
        for Unpaid { turn, .. } in theirs.collect::<Vec<_>>() {
            let reason = "other machines got a different result, so this one may be faulty";
            let _ = turn.refuse_to_pay(reason.into()).await;
        }
        Ok(())
    }

    /// Saves the results that nobody is going to question any more, and pays
    /// for them.
    async fn settle(&mut self, current: &mut CurrentRound) -> Result<()> {
        let is_settled = |unit| !current.audit.is_watching(unit);
        for (unit, opinion) in current.round.take_unsaved(is_settled) {
            self.results.save(current.units.round(), unit, &opinion)?;
        }
        let unpaid = current.unpaid.extract_if(.., |unpaid| is_settled(unpaid.unit));
        self.pay(unpaid.collect()).await
    }

    async fn pay(&mut self, workers: Vec<Unpaid>) -> Result<()> {
        workers.iter().for_each(|unpaid| self.tally.learn_price(unpaid.work));
        for Unpaid { turn, .. } in workers {
            let credits = self.tally.pay(turn.worker, 1)?;
            // If the worker is gone, it will read our receipt another time.
            let _ = turn.accept(credits).await;
        }
        Ok(())
    }

    /// One more round is over. Says when the last one is going to be, if so many are left.
    pub fn count_round(&mut self, left: u32) {
        let rounds = self.rounds.get_or_insert_with(|| Rounds::since(Instant::now()));
        self.job.progress.show_expected_end(Some(rounds.one_is_over(left)));
    }

    /// The same for some that are over without us. Each has taken so long.
    pub fn count_rounds(&mut self, times: impl IntoIterator<Item = Duration>, left: u32) {
        let rounds = self.rounds.get_or_insert_with(|| Rounds::since(Instant::now()));
        self.job.progress.show_expected_end(Some(rounds.add(times, left)));
    }

    fn tell(&self, line: String) {
        self.job.progress.tell(line);
    }

    fn describe(&self, unit: u32, current: &CurrentRound) -> String {
        self.job.manifest.describe_unit(current.units.round(), unit)
    }

    fn names_of(&self, opinions: &[Opinion]) -> String {
        let names = opinions.iter().map(|opinion| self.node.name_of(opinion.worker));
        names.collect::<Vec<_>>().join(" and ")
    }
}

impl CurrentRound {
    fn has_work_for(&self, worker: NodeId, machine: Option<&MachineInfo>) -> bool {
        // Until a worker says how fast it is, assume the best.
        let speed = machine.map_or(f64::INFINITY, |machine| machine.speed);
        let can_start = self.may_start_on(worker) && self.round.has_work_for(speed);
        can_start || self.can_repeat(worker, machine)
    }

    fn can_repeat(&self, worker: NodeId, machine: Option<&MachineInfo>) -> bool {
        self.may_be_repeated_on(worker) && self.audit.has_work_for(worker, machine)
    }

    /// The machine for a whole job, once it is free.
    fn goes_to(&self) -> Option<NodeId> {
        let place = self.place.as_ref()?;
        place.after.is_none().then_some(place.machine)
    }

    /// Whether another whole job comes first on the machine where this one goes.
    fn has_to_wait(&self) -> bool {
        self.place.as_ref().is_some_and(|place| place.after.is_some())
    }

    /// When our owner should know that we are still waiting for a machine.
    fn time_to_explain(&self) -> Instant {
        self.last_end.max(self.free_since) + TIME_TO_EXPLAIN
    }

    /// Whether this worker may get a unit that nobody has done.
    fn may_start_on(&self, worker: NodeId) -> bool {
        !self.is_whole || self.goes_to() == Some(worker)
    }

    /// Whether this worker has time for second opinions. Other whole jobs come first,
    /// unless we have to find out who is wrong.
    fn may_be_repeated_on(&self, worker: NodeId) -> bool {
        !self.busy.contains(&worker) || self.audit.disputes().next().is_some()
    }

    /// Whether some units are left, and nobody is doing them or is about to.
    fn is_idle(&self) -> bool {
        self.granted.is_empty() && self.runs.is_empty() && !self.round.is_over()
    }
}

/// Runs a unit on a worker, and makes sure that what comes back is of use.
async fn run_and_check(
    node: Arc<Node>,
    job: Arc<Job>,
    mut turn: GrantedTurn,
    unit: WorkUnit,
    mut reporter: Reporter,
) -> Result<EndOfRun> {
    let worker = turn.worker;
    let tell = |news| {
        if unit.errand.is_some() && matches!(news, News::Started) {
            node.jobs.keepers.is_ready(job.number);
        }
        reporter.hear(news);
    };
    let mut result = tokio::select! {
        result = turn.run(&unit, &node.store, tell) => Some(result),
        () = job.wait_until_left_out(worker) => None,
    };
    node.remember_line(worker);
    if let Some(Ok(delivery)) = &mut result
        && let Some(failure) = find_fault(&node, &job, worker, &unit, delivery).await?
    {
        result = Some(Err(failure));
    }
    Ok(EndOfRun { turn, unit: unit.unit, result, reporter })
}

/// Returns why the results of a unit are of no use, if so. If they hold a state to
/// average, takes note of what it is like.
pub async fn find_fault(
    node: &Arc<Node>,
    job: &Job,
    worker: NodeId,
    unit: &WorkUnit,
    delivery: &mut Delivery,
) -> Result<Option<Failure>> {
    if delivery.results.is_empty() {
        return Ok(Some(Failure::Unit("it wrote nothing to /out".into())));
    }
    if let Work::Rounds { state: name, units, .. } = &job.manifest.work {
        let Some(state) = delivery.find(name) else {
            return Ok(Some(Failure::Unit(format!("it did not write its state, {name}"))));
        };
        // A single state is not averaged, so it can be anything.
        if *units > 1 {
            match outline_of(state.hash, node.store.clone()).await {
                Ok(outline) => delivery.outline = Some(outline),
                Err(error) => {
                    let reason = format!("its state, {name}, cannot be averaged: {error:#}");
                    return Ok(Some(Failure::Unit(printable(&reason))));
                }
            }
        }
    }
    // The job may have a check of its own. What we did ourselves needs none.
    if let Some(check) = &job.manifest.verify.check
        && worker != node.id
        && let Some(fault) = verify::find_fault(node, check, unit, delivery).await?
    {
        return Ok(Some(Failure::Worker(anyhow!("the job's check refuses it: {fault}"))));
    }
    Ok(None)
}

/// Reads what a state is like, without keeping everything else waiting.
async fn outline_of(state: FileHash, store: Arc<Store>) -> Result<Outline> {
    tokio::task::spawn_blocking(move || Outline::of(&store.read(state)?)).await?
}
