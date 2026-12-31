//! Carries a training through, one round after the other.
//!
//! Each round starts from the state that the one before has left. As long as we are here,
//! `scheduler.rs` hands out each of them. But the machine that keeps a whole training goes
//! on by itself when we are away. When we are back, what it has done comes first.

use std::collections::{BTreeMap, BTreeSet};
use std::slice;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::time::{Instant, sleep, sleep_until};

use crate::audit::Opinion;
use crate::best::{self, BestRound, Search};
use crate::collecting::{self, Collected, Collector};
use crate::job::{UnitFile, WorkUnit};
use crate::jobs::Job;
use crate::keepers::Keeper;
use crate::net;
use crate::node::Node;
use crate::progress::UnitState;
use crate::quantity::TimeSpan;
use crate::reduce;
use crate::reporter::Reporter;
use crate::scheduler::{self, RoundEnd, Scheduler};
use crate::store::{Reservation, Store};
use crate::units::{self, Units};

/// If a machine that has our job does not come back in this time, we say what we are
/// waiting for.
const TIME_TO_EXPLAIN: Duration = Duration::from_secs(5);
/// A connection that has just broken may still seem to be there for a moment.
const TIME_TO_TRY_AGAIN: Duration = Duration::from_millis(300);

pub struct Training<'a> {
    node: Arc<Node>,
    job: Arc<Job>,
    scheduler: &'a mut Scheduler,
    /// What other machines call the job.
    name: String,
    /// The result that holds the state.
    state_name: &'a str,
    /// What the next round starts from.
    files: Vec<UnitFile>,
    /// Keeps the last state in the store.
    _state_kept: Option<Reservation>,
    /// How many rounds are done.
    done: u32,
    /// The report on a round that was running when we lost sight of its machine.
    halfway: Option<Reporter>,
}

/// Does the rounds that are left of a job, or those that are of use.
pub async fn run(
    node: Arc<Node>,
    job: Arc<Job>,
    files: Vec<UnitFile>,
    state_name: &str,
    scheduler: &mut Scheduler,
) -> Result<()> {
    let mut training = Training {
        name: units::new_name(&job.manifest),
        done: scheduler.results.rounds_done()?,
        node,
        job,
        scheduler,
        state_name,
        files,
        _state_kept: None,
        halfway: None,
    };
    training.find_the_last_state()?;
    while let Some(units) = training.next_round()? {
        if !training.catch_up(&units).await? {
            training.do_round(units).await?;
        }
    }
    Ok(())
}

impl Training<'_> {
    /// Goes on from the last round that is done, if there is one.
    fn find_the_last_state(&mut self) -> Result<()> {
        self.job.tell_what_is_done(self.done, self.job.manifest.rounds(), "round");
        let Some((state, kept)) = self.scheduler.results.last_state()? else { return Ok(()) };
        // The node may have stopped before it could compare this round with the others.
        let last = self.done - 1;
        let news = best::compare(&self.job, &self.scheduler.results, last, &state)?;
        if !news.is_empty() {
            self.tell(format!("round {last} was done{news}"));
        }
        self.start_from(&state, kept);
        Ok(())
    }

    fn start_from(&mut self, state: &UnitFile, kept: Reservation) {
        self.files = units::with_state(&self.files, self.state_name, state);
        self._state_kept = Some(kept);
    }

    /// The units of the next round. There are none if the training ends here.
    fn next_round(&self) -> Result<Option<Units>> {
        if self.done >= self.job.manifest.rounds() {
            return Ok(None);
        }
        if let Some(reason) = best::reason_to_end(&self.job, self.done)? {
            self.tell(reason);
            return Ok(None);
        }
        Units::new(&self.job.manifest, &self.name, self.done, self.files.clone()).map(Some)
    }

    /// Hands out the next round, and saves what it leaves.
    async fn do_round(&mut self, units: Units) -> Result<()> {
        let round = units.round();
        self.scheduler.results.discard_round(round)?;
        let opinions = match self.scheduler.run_round(units, &BTreeMap::new()).await? {
            RoundEnd::Done(opinions) => opinions,
            RoundEnd::AskKeeper(halfway) => {
                self.halfway = halfway;
                return Ok(());
            }
        };
        best::check(&self.job, round).inspect_err(|_| {
            let to_do_again = vec![UnitState::ToDo; opinions.len()];
            self.job.progress.show_units(round, to_do_again);
        })?;
        let average = average_states(&opinions, self.state_name, &self.node.store)?;
        self.scheduler.results.save_round(round, &opinions, &average)?;
        let kept = self.node.store.reserve(slice::from_ref(&average))?;
        let news = best::compare(&self.job, &self.scheduler.results, round, &average)?;
        self.start_from(&average, kept);
        self.done += 1;
        let left = self.job.manifest.rounds() - self.done;
        self.scheduler.count_round(left);
        let time = self.job.time_left().map_or_else(String::new, |time| format!(" in {time}"));
        self.tell(format!("round {round} is done, {left} to go{time}{news}"));
        Ok(())
    }

    /// If the machine that keeps the training may have gone on without us, takes what it
    /// has done. Returns false if the next round is for us to hand out.
    async fn catch_up(&mut self, units: &Units) -> Result<bool> {
        let (keepers, job) = (&self.node.jobs.keepers, self.job.number);
        let Some(keeper) = keepers.ahead_with(job, &self.node.network) else { return Ok(false) };
        if !self.job.may_run_on(keeper.worker) {
            self.do_without(&keeper, "you want it elsewhere")?;
            return Ok(false);
        }
        if !self.wait_for(&keeper).await {
            // If it comes back in time, we hear about this round from the beginning.
            self.halfway = None;
            self.node.jobs.keepers.give_up(job);
            return Ok(false);
        }
        self.scheduler.take_seat_on(keeper.worker, units).await;
        let asked_at = Instant::now();
        let mut collector = Collector {
            node: &self.node,
            job: &self.job,
            keeper: &keeper,
            results: &self.scheduler.results,
            halfway: &mut self.halfway,
        };
        let collect = async {
            let conversation = self.node.network.talk_to(keeper.worker).await?;
            collector.collect(units.round(), conversation).await
        };
        let collected = tokio::select! {
            collected = collect => Some(collected),
            () = self.job.wait_until_left_out(keeper.worker) => None,
        };
        self.job.progress.show_nothing_running();
        match collected {
            None => Ok(true),
            // One more round may be running there, so we ask again after this.
            Some(Ok(Some(collected))) => self.take(collected, &keeper, units).await.map(|()| true),
            Some(Ok(None)) => {
                if units.round() == 0 {
                    // It has only waited there, so it may still begin elsewhere.
                    self.scheduler.give_up_seat();
                }
                self.node.jobs.keepers.is_known(job, asked_at);
                Ok(false)
            }
            Some(Err(error)) if net::is_out_of_reach(&error) => {
                sleep(TIME_TO_TRY_AGAIN).await;
                Ok(true)
            }
            Some(Err(error)) if collecting::is_our_fault(&error) => {
                let name = self.node.name_of(keeper.worker);
                Err(error).with_context(|| {
                    format!(
                        "cannot save what {name} has done without us. It is still there: correct \
                         this, and run \"mulo resume {job}\""
                    )
                })
            }
            Some(Err(error)) => self.do_without(&keeper, &format!("{error:#}")).map(|()| false),
        }
    }

    /// Waits until the machine that keeps the training is here. Returns false if the job
    /// goes on without it.
    async fn wait_for(&self, keeper: &Keeper) -> bool {
        let (network, worker) = (&self.node.network, keeper.worker);
        let is_here = network.connected().contains(&worker);
        if is_here || keeper.is_given_up {
            return is_here;
        }
        let is_the_only_one = || self.job.only_on() == BTreeSet::from([worker]);
        let (name, time) = (self.node.name_of(worker), network.time_to_come_back());
        let (mut choices, mut keepers) = (self.job.choices(), self.node.jobs.keepers.changes());
        let time_to_explain = Instant::now() + TIME_TO_EXPLAIN;
        let time_to_decide = Instant::now() + time.saturating_sub(network.time_without(worker));
        let (mut has_explained, mut has_decided) = (false, false);
        let is_back = loop {
            tokio::select! {
                () = network.wait_until_connected(worker) => break true,
                // Our owner has just said where the job may go. If that is not only there,
                // they do not want to wait.
                Ok(()) = choices.changed() => if !is_the_only_one() { break false },
                Ok(()) = keepers.changed() => {
                    if self.node.jobs.keepers.of(self.job.number).is_none() {
                        break false;
                    }
                }
                () = sleep_until(time_to_explain), if !has_explained => {
                    has_explained = true;
                    self.job.progress.show_waiting_for(Some(format!("{name}, which can go on by itself")));
                    self.job.progress.show_expected_end(None);
                    self.tell(format!(
                        "waiting for {name}: it can go on with this job by itself. To go on \
                         elsewhere from round {}, run \"mulo move {} --anywhere\"",
                        self.done, self.job.number
                    ));
                }
                () = sleep_until(time_to_decide), if !has_decided => {
                    has_decided = true;
                    if network.has_left_us(worker) && !is_the_only_one() {
                        self.tell(format!(
                            "{name} has been out of reach for {}, so other machines may go on \
                             from round {}",
                            TimeSpan(time.as_secs()).in_words(), self.done
                        ));
                        break false;
                    }
                }
            }
        };
        self.job.progress.show_waiting_for(None);
        is_back
    }

    /// Takes the rounds that a machine has done without us, as far as they are good. Fails
    /// if the training has gone wrong there.
    async fn take(&mut self, collected: Collected, keeper: &Keeper, units: &Units) -> Result<()> {
        let (mut search, mut news, mut wrong) = (Search::of(&self.job), Vec::new(), None);
        for (round, _) in &collected.rounds {
            if let Err(error) = best::check(&self.job, *round) {
                wrong = Some(error);
                break;
            }
            let compare = |search: &mut Search| search.compare(&self.job, *round);
            news.push(search.as_mut().map_or_else(String::new, compare));
        }
        let good = &collected.rounds[..news.len()];
        let best = search.as_ref().and_then(Search::best);
        let best = best.filter(|best| best.round >= units.round());
        if let Some(fault) = self.find_fault(good, best, units).await? {
            for (round, _) in &collected.rounds {
                self.scheduler.results.discard_round(*round)?;
            }
            self.do_without(keeper, &fault)?;
            collected.refuse(fault).await;
            return Ok(());
        }

        self.save(good, best)?;
        for ((round, opinion), news) in good.iter().zip(news) {
            let left = self.job.manifest.rounds() - round - 1;
            self.job.progress.show_units(*round, vec![UnitState::DoneBy(opinion.worker)]);
            self.tell(format!("round {round} is done, {left} to go{news}"));
        }
        // Only now the machine may forget them.
        let credits = self.scheduler.tally.count_and_pay(keeper.worker, &collected.rounds)?;
        collected.accept(credits).await;
        let Some(error) = wrong else { return Ok(()) };
        self.node.jobs.keepers.dismiss(self.job.number)?;
        Err(error)
    }

    /// Checks the states that we are going to keep: that of the last round, and that of the
    /// best one. Returns what is wrong with them, if anything is.
    async fn find_fault(
        &self,
        rounds: &[(u32, Opinion)],
        best: Option<&BestRound>,
        units: &Units,
    ) -> Result<Option<String>> {
        let last = rounds.last().map(|(round, _)| *round);
        let is_kept = |round| Some(round) == last || best.is_some_and(|best| best.round == round);
        for (round, opinion) in rounds.iter().filter(|(round, _)| is_kept(*round)) {
            if opinion.delivery.find(self.state_name).is_none() {
                return Ok(Some(format!("round {round} has left no state, {}", self.state_name)));
            }
            let unit = WorkUnit { round: *round, ..units.unit(0) };
            let (worker, mut delivery) = (opinion.worker, opinion.delivery.clone());
            let find = scheduler::find_fault(&self.node, &self.job, worker, &unit, &mut delivery);
            if let Some(failure) = find.await? {
                return Ok(Some(format!("in round {round}, {failure}")));
            }
        }
        Ok(None)
    }

    /// From now on these rounds are done, and the next one starts from the last of them.
    fn save(&mut self, rounds: &[(u32, Opinion)], best: Option<&BestRound>) -> Result<()> {
        let state_of = |number: u32| {
            let round = rounds.iter().find(|(round, _)| *round == number);
            round.and_then(|(_, opinion)| opinion.delivery.find(self.state_name))
        };
        let Some((last, _)) = rounds.last() else { return Ok(()) };
        let state = state_of(*last).context("the last round has left no state")?;
        let best = best.and_then(|best| Some((best, state_of(best.round)?)));
        self.scheduler.results.save_rounds(rounds, state, best)?;
        best.iter().for_each(|(best, _)| self.job.progress.show_best(BestRound::clone(best)));

        let kept = self.node.store.reserve(slice::from_ref(state))?;
        self.start_from(state, kept);
        self.done = last + 1;
        let seconds = rounds.iter().map(|(_, opinion)| opinion.delivery.took.seconds);
        let times = seconds.map(Duration::from_secs_f64);
        self.scheduler.count_rounds(times, self.job.manifest.rounds() - self.done);
        Ok(())
    }

    /// Nothing that a machine may have done without us counts, for this reason.
    fn do_without(&mut self, keeper: &Keeper, reason: &str) -> Result<()> {
        self.tell(format!(
            "this job goes on from round {}, without what {} may have done by itself: {reason}",
            self.done,
            self.node.name_of(keeper.worker)
        ));
        self.halfway = None;
        self.node.jobs.keepers.dismiss(self.job.number)
    }

    fn tell(&self, line: String) {
        self.job.progress.tell(line);
    }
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
