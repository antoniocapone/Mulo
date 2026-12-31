//! Decides who uses this machine next.
//!
//! Requesters wait here for their turn. A turn is permission to run one work
//! unit on part of the machine. Our own jobs come first, and the others share
//! what is left as `merit.rs` explains.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use chrono::{DateTime, Local, TimeDelta, Utc};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use tracing::warn;

use crate::asking::Asking;
use crate::availability::{Availability, TIME_BETWEEN_LOOKS, time_since};
use crate::job::{GpuUse, Limits, Needs};
use crate::ledger::Ledger;
use crate::libraries::LibraryName;
use crate::load::Units;
use crate::machine::Device;
use crate::merit::{self, Road};
use crate::net::NodeId;
use crate::quantity::{Alone, Hours, Size, count};
use crate::runner::MachineInfo;
use crate::settings::Settings;

const MOST_WISHES: usize = 50;
/// Whoever takes a laptop to another room plugs it in again within this time, and
/// the work of others goes on.
pub const TIME_TO_PLUG_IN_AGAIN: TimeDelta = TimeDelta::minutes(2);
/// Our owner may look at them only once a day.
const TIME_TO_FORGET_WISHES: Duration = Duration::from_secs(24 * 3600);

pub struct Queue {
    us: NodeId,
    ledger: Arc<Ledger>,
    settings: Mutex<Settings>,
    /// How much memory the GPU has in all, if anybody can tell.
    gpu_memory: Option<Size>,
    /// When the machine began to run on its battery, if it does now.
    unplugged_at: Mutex<Option<DateTime<Local>>>,
    /// The libraries that others wanted to bring when they were not allowed.
    wishes: Asking<(NodeId, LibraryName)>,
    state: Mutex<State>,
    /// Rung whenever someone may have become next.
    changed: Notify,
}

#[derive(Default)]
struct State {
    /// Whoever is waiting or being served, in order of arrival.
    claims: Vec<Claim>,
    last_ticket: u64,
    road: Road,
}

/// A part of the machine that a requester wants, or is using.
struct Claim {
    ticket: u64,
    requester: NodeId,
    limits: Limits,
    device: Device,
    /// How much work this part of the machine does in a second.
    speed: f64,
    /// Missing until its turn comes.
    usage: Option<Usage>,
    /// The name of the unit that is running, once we know it.
    unit: Option<String>,
}

/// How much work a part of the machine has done for a requester.
struct Usage {
    work: f64,
    counted_until: Instant,
}

/// A place in the queue, which becomes permission to run one unit. Dropping it
/// gives up the place, or frees that part of the machine.
pub struct Turn {
    queue: Arc<Queue>,
    ticket: u64,
}

/// A unit that is running here for another node.
pub struct UnitOfOthers {
    pub requester: NodeId,
    pub name: String,
    pub cpus: u32,
    pub device: Device,
}

impl Queue {
    pub fn new(
        us: NodeId,
        ledger: Arc<Ledger>,
        settings: Settings,
        gpu_memory: Option<Size>,
    ) -> Arc<Queue> {
        let (settings, unplugged_at) = (Mutex::new(settings), Mutex::default());
        let wishes = Asking::new(MOST_WISHES, TIME_TO_FORGET_WISHES);
        let (state, changed) = (Mutex::default(), Notify::new());
        Arc::new(Queue { us, ledger, settings, gpu_memory, unplugged_at, wishes, state, changed })
    }

    /// Says which device would run a unit with these needs, or why this machine
    /// does not accept it.
    pub fn device_for(&self, requester: NodeId, needs: &Needs) -> Result<Device> {
        let (settings, limits) = (self.settings(), &needs.limits);
        // This comes first, because our owner can decide about it even while
        // the machine is not lent.
        if requester != self.us
            && let Some(libraries) = &needs.libraries
        {
            self.check_libraries(requester, &libraries.names, &settings.libraries)?;
        }
        // Docker takes a limit of zero for no limit at all.
        ensure!(
            limits.cpus > 0 && limits.memory > Size(0),
            "a job must say how many CPUs and how much memory it needs"
        );
        let hint = |option| format!("its owner can change this with \"mulo share {option}\"");
        ensure!(
            limits.cpus <= settings.cpus,
            "it lends {}, but the job needs {}: {}",
            count(settings.cpus, "CPU"),
            limits.cpus,
            hint("--cpus")
        );
        ensure!(
            limits.memory <= settings.memory,
            "it lends {} of memory, but the job needs {}: {}",
            settings.memory,
            limits.memory,
            hint("--memory")
        );
        ensure!(
            limits.timeout <= settings.longest_unit,
            "it lends itself for {} at most, but the job may need {}: {}",
            settings.longest_unit,
            limits.timeout,
            hint("--longest")
        );
        // For what a unit brings, and then for what it writes.
        let room = needs.files.max(limits.results);
        ensure!(
            room <= settings.cache,
            "it has room for {} of files, but the job needs {room}: {}",
            settings.cache,
            hint("--cache")
        );
        ensure!(settings.gpu || limits.gpu != GpuUse::Required, "it lends no GPU");
        // A GPU that is too small is as good as none.
        let too_small = limits.gpu_memory.zip(self.gpu_memory).filter(|(needed, all)| needed > all);
        if let (Some((needed, all)), GpuUse::Required) = (too_small, limits.gpu) {
            bail!("its GPU has {all} of memory, but the job needs {needed}");
        }
        if requester != self.us && self.availability_with(&settings) == Availability::NotNow {
            match (settings.hours, settings.stop_at) {
                _ if self.end_on_battery(&settings).is_some_and(|end| end <= Local::now()) => {
                    bail!("it runs on its battery at the moment")
                }
                (Hours::Between { from, to }, None) => {
                    bail!("it only lends itself from {from} to {to}")
                }
                _ => bail!("its owner is not lending it at the moment"),
            }
        }
        let use_gpu = settings.gpu && limits.gpu != GpuUse::Never && too_small.is_none();
        Ok(if use_gpu { Device::Cuda } else { Device::Cpu })
    }

    /// Fails if our owner has not allowed some of these libraries. Whoever wants
    /// them is remembered.
    fn check_libraries(
        &self,
        requester: NodeId,
        wanted: &BTreeSet<LibraryName>,
        allowed: &BTreeSet<LibraryName>,
    ) -> Result<()> {
        let missing: Vec<&LibraryName> = wanted.difference(allowed).collect();
        for name in &missing {
            self.wishes.add((requester, LibraryName::clone(name)));
        }
        let names: Vec<String> = missing.iter().map(ToString::to_string).collect();
        ensure!(
            names.is_empty(),
            "its owner has not allowed {} yet: run \"mulo share --allow {}\" there",
            names.join(" and "),
            names.join(" ")
        );
        Ok(())
    }

    /// The libraries that others would like to bring here, and may not.
    pub fn wishes(&self) -> BTreeSet<(NodeId, LibraryName)> {
        let settings = self.settings();
        let mut wishes = self.wishes.list();
        wishes.retain(|(_, library)| !settings.libraries.contains(library));
        wishes
    }

    /// The same limits, reduced to what this machine lends.
    pub fn reduced_to_fit(&self, limits: &Limits) -> Limits {
        let settings = self.settings();
        let gpu = match limits.gpu {
            GpuUse::Required => GpuUse::Preferred,
            other => other,
        };
        Limits {
            gpu,
            cpus: limits.cpus.min(settings.cpus),
            memory: limits.memory.min(settings.memory),
            gpu_memory: None,
            timeout: limits.timeout.min(settings.longest_unit),
            results: limits.results.min(settings.cache),
        }
    }

    /// Lends this much from now on. Units that are running are left alone, unless
    /// the machine is no longer lent at all.
    pub fn change_settings(&self, settings: Settings) {
        *self.settings() = settings;
        self.changed.notify_waiters();
    }

    /// What the owner lends at the moment.
    pub fn lent(&self) -> Settings {
        self.settings().clone()
    }

    /// Whether others may use this machine, and until when.
    pub fn availability(&self) -> Availability {
        self.availability_with(&self.settings())
    }

    fn availability_with(&self, settings: &Settings) -> Availability {
        let ends = settings.stop_at.into_iter().chain(self.end_on_battery(settings));
        Availability::at(Local::now(), settings.hours, ends)
    }

    /// When a machine that was unplugged goes back to its owner, or already did.
    /// Missing if it is plugged in, or lent on its battery too.
    pub fn end_on_battery(&self, settings: &Settings) -> Option<DateTime<Local>> {
        let unplugged_at = self.unplugged_at.lock().unwrap().filter(|_| !settings.on_battery)?;
        Some(unplugged_at + TIME_TO_PLUG_IN_AGAIN)
    }

    /// Hears from `power.rs` that the machine was unplugged, or plugged in again.
    pub fn set_unplugged_at(&self, time: Option<DateTime<Local>>) {
        *self.unplugged_at.lock().unwrap() = time;
        self.changed.notify_waiters();
    }

    /// Whether the machine runs on its battery now.
    pub fn is_unplugged(&self) -> bool {
        self.unplugged_at.lock().unwrap().is_some()
    }

    /// Takes the machine back from the others, because the node is closing.
    pub fn close(&self) {
        self.change_settings(Settings { hours: Hours::Never, ..self.lent() });
    }

    /// Waits until this requester may no longer use the machine. We always may.
    pub async fn wait_until_taken_back_from(&self, requester: NodeId) {
        let is_ours = requester == self.us;
        self.wait_for_availability(|now| !is_ours && now == Availability::NotNow).await;
    }

    /// Waits until this machine has gone on with something for longer than our owner wants,
    /// if its requester has been away since then. Returns how long they want.
    pub async fn wait_until_too_long_alone(&self, since: DateTime<Utc>) -> Alone {
        loop {
            // Listen before looking, or we could miss a change in between.
            let changed = self.changed.notified();
            let alone = self.settings().alone;
            let time_left = match alone {
                Alone::Never => Duration::ZERO,
                Alone::For(time) => time.as_duration().saturating_sub(time_since(since)),
            };
            if time_left.is_zero() {
                return alone;
            }
            let _ = timeout(time_left.min(TIME_BETWEEN_LOOKS), changed).await;
        }
    }

    /// Waits until the machine is lent as somebody wants. This looks again now and
    /// then, and whenever its owner changes something.
    pub async fn wait_for_availability(&self, is_wanted: impl Fn(Availability) -> bool) {
        loop {
            // Listen before looking, or we could miss a change in between.
            let changed = self.changed.notified();
            let availability = self.availability();
            if is_wanted(availability) {
                return;
            }
            let _ = timeout(availability.time_to_look_again(), changed).await;
        }
    }

    pub fn units_of_others(&self) -> Vec<UnitOfOthers> {
        let state = self.state.lock().unwrap();
        let of_others = state.claims.iter().filter(|claim| claim.requester != self.us);
        let show = |claim: &Claim| {
            Some(UnitOfOthers {
                requester: claim.requester,
                name: claim.unit.clone()?,
                cpus: claim.limits.cpus,
                device: claim.device,
            })
        };
        of_others.filter_map(show).collect()
    }

    /// How many units have a part of the machine, and how many wait for one.
    pub fn units(&self) -> Units {
        let state = self.state.lock().unwrap();
        let running = state.claims.iter().filter(|claim| claim.usage.is_some()).count();
        let waiting = state.claims.len() - running;
        Units { running: running as u32, waiting: waiting as u32 }
    }

    /// Whether a part of the machine is working for others, or about to: their
    /// files may still be arriving.
    pub fn is_used_by_others(&self) -> bool {
        let state = self.state.lock().unwrap();
        let of_others = |claim: &Claim| claim.requester != self.us;
        state.claims.iter().any(|claim| of_others(claim) && claim.usage.is_some())
    }

    fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap()
    }

    /// Waits until it is this requester's turn to use a part of the machine,
    /// described by `machine`.
    pub async fn wait_for_turn(
        self: &Arc<Queue>,
        requester: NodeId,
        needs: &Needs,
        machine: &MachineInfo,
    ) -> Result<Turn> {
        let turn = self.join(requester, &needs.limits, machine);
        loop {
            // Listen before looking, or we could miss a change in between.
            let changed = self.changed.notified();
            // While we were waiting, the owner may have changed what it lends,
            // or the hours in which it lends may have ended.
            let device = self.device_for(requester, needs)?;
            ensure!(device == machine.device, "its owner has just changed what it lends");
            if self.start_if_next(turn.ticket) {
                return Ok(turn);
            }
            tokio::select! {
                () = changed => {}
                () = self.wait_until_taken_back_from(requester) => {}
            }
        }
    }

    fn join(self: &Arc<Queue>, requester: NodeId, limits: &Limits, machine: &MachineInfo) -> Turn {
        let mut state = self.state_until_now();
        if !state.claims.iter().any(|claim| claim.requester == requester) {
            state.road.enter(requester);
        }
        state.last_ticket += 1;
        let ticket = state.last_ticket;
        state.claims.push(Claim {
            ticket,
            requester,
            limits: limits.clone(),
            device: machine.device,
            speed: machine.speed,
            usage: None,
            unit: None,
        });
        Turn { queue: self.clone(), ticket }
    }

    /// Gives up a place, or frees a part of the machine.
    fn leave(&self, ticket: u64) {
        let mut state = self.state_until_now();
        let place = state.claims.iter().position(|claim| claim.ticket == ticket);
        let Claim { requester, usage, .. } = state.claims.remove(place.unwrap());
        drop(state);
        // The requester has used the machine, whatever came out of it. But if our
        // owner has just taken it back, that was for nothing.
        if let Some(usage) = usage
            && requester != self.us
            && self.availability() != Availability::NotNow
            && let Err(error) = self.ledger.record_given(requester, usage.work)
        {
            warn!("could not record the work done for others: {error:#}");
        }
        self.changed.notify_waiters();
    }

    fn start_if_next(&self, ticket: u64) -> bool {
        let mut state = self.state_until_now();
        // The next in line may need more room than there is now. Nobody
        // overtakes it, or a large unit could wait forever.
        let may_start = self
            .next_in_line(&state)
            .is_some_and(|next| next.ticket == ticket && self.has_room_for(next, &state));
        if may_start {
            state.start(ticket);
            // There may be room for the next one too, which has looked too early.
            self.changed.notify_waiters();
        }
        may_start
    }

    fn next_in_line<'a>(&self, state: &'a State) -> Option<&'a Claim> {
        let waiting = state.claims.iter().filter(|claim| claim.usage.is_none());
        let position = |claim: &Claim| state.road.position(claim.requester);
        let ours = waiting.clone().find(|claim| claim.requester == self.us);
        ours.or_else(|| waiting.min_by(|a, b| position(a).total_cmp(&position(b))))
    }

    fn has_room_for(&self, claim: &Claim, state: &State) -> bool {
        let running = |other: &&Claim| other.usage.is_some();
        self.is_there_room(&claim.limits, claim.device, state.claims.iter().filter(running))
    }

    /// Whether a unit could start here now, if nobody else were waiting.
    pub fn has_room_now(&self, limits: &Limits, device: Device) -> bool {
        let state = self.state.lock().unwrap();
        let running = state.claims.iter().filter(|claim| claim.usage.is_some());
        self.is_there_room(limits, device, running)
    }

    /// Whether a unit can run here together with all of `these`.
    fn is_there_room<'a>(
        &self,
        limits: &Limits,
        device: Device,
        these: impl Iterator<Item = &'a Claim> + Clone,
    ) -> bool {
        let settings = self.settings();
        let cpus: u32 = these.clone().map(|other| other.limits.cpus).sum();
        let memory: u64 = these.clone().map(|other| other.limits.memory.0).sum();
        let is_gpu_in_use = these.into_iter().any(|other| other.device == Device::Cuda);
        cpus + limits.cpus <= settings.cpus
            && Size(memory + limits.memory.0) <= settings.memory
            && !(device == Device::Cuda && is_gpu_in_use)
    }

    /// How much of the time this machine would work for a requester that has such
    /// units, from 0 to 1, if all those that are here now go on wanting it.
    pub fn share_for(&self, requester: NodeId, limits: &Limits, device: Device) -> f64 {
        let state = self.state.lock().unwrap();
        let others = state.claims.iter().filter(|claim| claim.requester != requester);
        if requester == self.us || self.is_there_room(limits, device, others.clone()) {
            return 1.0;
        }
        // Our own jobs come first, for as long as they need.
        let (ours, others): (Vec<_>, Vec<_>) = others.partition(|claim| claim.requester == self.us);
        if !self.is_there_room(limits, device, ours.into_iter()) {
            return 0.0;
        }
        let others = others.into_iter().map(|claim| claim.requester);
        let requesters = others.chain([requester]).collect();
        let debts = self.ledger.debts().unwrap_or_default();
        merit::shares(&debts.split_among(&requesters))[&requester]
    }

    /// Counts the work done until now, and moves the requesters along the road
    /// accordingly. Every decision starts from here.
    fn state_until_now(&self) -> MutexGuard<'_, State> {
        let mut guard = self.state.lock().unwrap();
        let State { claims, road, .. } = &mut *guard;
        let others = claims.iter().map(|claim| claim.requester).filter(|node| *node != self.us);
        let debts = self.ledger.debts().unwrap_or_default();
        let shares = merit::shares(&debts.split_among(&others.collect()));

        let now = Instant::now();
        for claim in claims {
            let Some(usage) = &mut claim.usage else { continue };
            let work = (now - usage.counted_until).as_secs_f64() * claim.speed;
            usage.work += work;
            usage.counted_until = now;
            if let Some(share) = shares.get(&claim.requester) {
                road.advance(claim.requester, work, *share);
            }
        }
        guard
    }
}

impl State {
    fn start(&mut self, ticket: u64) {
        let claim = self.claim(ticket);
        claim.usage = Some(Usage { work: 0.0, counted_until: Instant::now() });
        let requester = claim.requester;
        self.road.give_turn(requester);
    }

    fn claim(&mut self, ticket: u64) -> &mut Claim {
        self.claims.iter_mut().find(|claim| claim.ticket == ticket).unwrap()
    }
}

impl Turn {
    /// Says which unit this turn is for, so that our owner can know.
    pub fn is_for(&self, unit: String) {
        self.queue.state.lock().unwrap().claim(self.ticket).unit = Some(unit);
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.queue.leave(self.ticket);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::time::Duration;

    use chrono::Local;
    use futures_util::poll;
    use tokio::time::sleep;

    use super::*;
    use crate::libraries::Libraries;
    use crate::quantity::TimeSpan;
    use crate::round::tests::{key_of, someone};

    fn settings() -> Settings {
        Settings {
            name: "worker".into(),
            cpus: 4,
            memory: Size::gigabytes(8),
            gpu: false,
            hours: Hours::Always,
            stop_at: None,
            on_battery: false,
            wake: false,
            longest_unit: TimeSpan::minutes(60),
            alone: Alone::Never,
            cache: Size::gigabytes(1),
            libraries: BTreeSet::new(),
            hidden: BTreeSet::new(),
            notify: None,
            images: BTreeMap::new(),
        }
    }

    /// A machine with 4 CPUs that belongs to number 0.
    fn queue() -> Arc<Queue> {
        let ledger = Ledger::open(Path::new(":memory:"), key_of(0)).unwrap();
        Queue::new(someone(0), Arc::new(ledger), settings(), Some(Size::gigabytes(8)))
    }

    fn limits(cpus: u32) -> Limits {
        Limits { cpus, memory: Size::gigabytes(1), ..Default::default() }
    }

    fn unit_with(limits: Limits) -> Needs {
        Needs { image: "torch".into(), libraries: None, files: Size(0), limits }
    }

    /// Any part of it does one credit of work in a second.
    fn machine() -> MachineInfo {
        MachineInfo { device: Device::Cpu, kind: "worker".into(), speed: 1.0 }
    }

    async fn wait_for_turn(queue: &Arc<Queue>, requester: u8, cpus: u32) -> Result<Turn> {
        let needs = unit_with(limits(cpus));
        queue.wait_for_turn(someone(requester), &needs, &machine()).await
    }

    /// Uses the whole machine again and again, for a second each time.
    async fn keep_working(queue: Arc<Queue>, requester: u8) {
        loop {
            let _turn = wait_for_turn(&queue, requester, 4).await.unwrap();
            sleep(Duration::from_secs(1)).await;
        }
    }

    #[tokio::test]
    async fn units_run_together_as_long_as_there_is_room() {
        let queue = queue();
        let first = wait_for_turn(&queue, 1, 2).await.unwrap();
        let _second = wait_for_turn(&queue, 2, 2).await.unwrap();
        let mut third = Box::pin(wait_for_turn(&queue, 3, 2));
        assert!(poll!(&mut third).is_pending());
        drop(first);
        assert!(poll!(&mut third).is_ready());
    }

    #[tokio::test]
    async fn others_use_the_machine_only_while_it_is_their_turn() {
        let queue = queue();
        let ours = wait_for_turn(&queue, 0, 4).await.unwrap();
        let mut theirs = Box::pin(wait_for_turn(&queue, 1, 4));
        assert!(poll!(&mut theirs).is_pending());
        assert!(!queue.is_used_by_others());
        drop(ours);
        let theirs = theirs.await.unwrap();
        assert!(queue.is_used_by_others());
        drop(theirs);
        assert!(!queue.is_used_by_others());
    }

    #[tokio::test]
    async fn small_units_do_not_overtake_a_large_one_that_is_waiting() {
        let queue = queue();
        let running = wait_for_turn(&queue, 1, 2).await.unwrap();
        let mut large = Box::pin(wait_for_turn(&queue, 2, 4));
        assert!(poll!(&mut large).is_pending());
        // Two CPUs are free, but the large unit was here before.
        let mut small = Box::pin(wait_for_turn(&queue, 3, 2));
        assert!(poll!(&mut small).is_pending());
        drop(running);
        assert!(poll!(&mut large).is_ready());
    }

    #[tokio::test(start_paused = true)]
    async fn the_machine_is_shared_in_proportion_to_what_we_owe() {
        let queue = queue();
        queue.ledger.record_received(someone(1), 300.0).unwrap();
        queue.ledger.record_received(someone(2), 100.0).unwrap();
        for requester in [1, 2, 3] {
            // The next unit is always waiting while the previous one runs.
            tokio::spawn(keep_working(queue.clone(), requester));
            tokio::spawn(keep_working(queue.clone(), requester));
        }
        sleep(Duration::from_secs(100)).await;

        let served = [1, 2, 3].map(|node| queue.ledger.history(someone(node)).unwrap().given);
        assert!((66.0..=74.0).contains(&served[0]), "{served:?}");
        assert!((22.0..=30.0).contains(&served[1]), "{served:?}");
        assert!((2.0..=6.0).contains(&served[2]), "the newcomer is served too: {served:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn short_units_do_not_lose_against_long_ones() {
        let queue = queue();
        let long = async {
            loop {
                let _turn = wait_for_turn(&queue, 1, 4).await.unwrap();
                sleep(Duration::from_secs(20)).await;
            }
        };
        let work = async { tokio::join!(long, keep_working(queue.clone(), 2)) };
        let _ = tokio::time::timeout(Duration::from_secs(400), work).await;
        let given = |node| queue.ledger.history(someone(node)).unwrap().given;
        assert!((given(1) - given(2)).abs() <= 40.0, "{} and {}", given(1), given(2));
    }

    #[tokio::test]
    async fn our_own_jobs_come_first() {
        let queue = queue();
        queue.ledger.record_received(someone(1), 300.0).unwrap();
        let running = wait_for_turn(&queue, 2, 4).await.unwrap();
        let mut theirs = Box::pin(wait_for_turn(&queue, 1, 4));
        let mut ours = Box::pin(wait_for_turn(&queue, 0, 4));
        assert!(poll!(&mut theirs).is_pending() && poll!(&mut ours).is_pending());
        drop(running);
        assert!(poll!(&mut theirs).is_pending() && poll!(&mut ours).is_ready());
    }

    #[tokio::test]
    async fn two_that_arrive_together_start_together_if_there_is_room() {
        let queue = queue();
        // The first has not even looked whether it is its turn, so the second waits.
        let first = queue.join(someone(1), &limits(2), &machine());
        let mut second = Box::pin(wait_for_turn(&queue, 2, 2));
        assert!(poll!(&mut second).is_pending());
        assert!(queue.start_if_next(first.ticket));
        assert!(poll!(&mut second).is_ready(), "nobody has told it that it is its turn");
    }

    #[tokio::test]
    async fn those_that_want_the_machine_leave_a_part_of_it_to_whoever_asks() {
        let queue = queue();
        let share = |who, cpus| queue.share_for(someone(who), &limits(cpus), Device::Cpu);
        assert_eq!(share(1, 4), 1.0, "nobody is here");
        let _running = wait_for_turn(&queue, 1, 2).await.unwrap();
        assert_eq!(share(2, 2), 1.0, "there is room for both");
        assert_eq!(share(2, 4), 0.5, "they take turns");
        let small = wait_for_turn(&queue, 2, 1).await.unwrap();
        assert_eq!(share(1, 3), 1.0, "there is room next to the others, without its own units");
        drop(small);
        let mut waiting = Box::pin(wait_for_turn(&queue, 3, 4));
        assert!(poll!(&mut waiting).is_pending());
        assert!((0.33..0.34).contains(&share(2, 4)), "who is waiting counts too");
        queue.ledger.record_received(someone(2), 100.0).unwrap();
        assert!(share(2, 4) > 0.9, "it has earned more than the others");
    }

    #[tokio::test]
    async fn our_own_jobs_leave_to_others_only_what_they_do_not_need() {
        let queue = queue();
        let share = |who, cpus| queue.share_for(someone(who), &limits(cpus), Device::Cpu);
        let _theirs = wait_for_turn(&queue, 1, 1).await.unwrap();
        let _ours = wait_for_turn(&queue, 0, 2).await.unwrap();
        assert_eq!(share(2, 3), 0.0);
        assert_eq!((share(2, 2), share(2, 1)), (0.5, 1.0));
        assert_eq!(share(0, 4), 1.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_counts_even_if_the_unit_is_cancelled() {
        let queue = queue();
        let turn = wait_for_turn(&queue, 1, 4).await.unwrap();
        sleep(Duration::from_secs(10)).await;
        drop(turn);
        assert_eq!(queue.ledger.history(someone(1)).unwrap().given, 10.0);
    }

    #[tokio::test]
    async fn whoever_is_waiting_is_told_when_the_owner_stops_lending() {
        let queue = queue();
        let _running = wait_for_turn(&queue, 1, 4).await.unwrap();
        let mut waiting = Box::pin(wait_for_turn(&queue, 2, 4));
        assert!(poll!(&mut waiting).is_pending());
        queue.change_settings(Settings { hours: Hours::Never, ..settings() });
        assert!(waiting.await.is_err());
        let ours = queue.device_for(someone(0), &unit_with(limits(4)));
        assert!(ours.is_ok(), "our own jobs still run");
    }

    /// Nothing else happens there, because our own unit goes on.
    #[tokio::test]
    async fn whoever_is_waiting_is_told_when_the_time_to_lend_is_over() {
        let queue = queue();
        let _ours = wait_for_turn(&queue, 0, 4).await.unwrap();
        let stop_at = Some(Local::now() + Duration::from_millis(100));
        queue.change_settings(Settings { stop_at, ..settings() });
        let waiting = wait_for_turn(&queue, 1, 4);
        let answer = timeout(Duration::from_secs(1), waiting).await.expect("nobody tells it");
        assert!(answer.err().unwrap().to_string().contains("not lending it"));
    }

    #[test]
    fn a_unit_that_needs_too_much_is_refused_with_the_reason() {
        let queue = queue();
        let answer = |limits| queue.device_for(someone(1), &unit_with(limits));
        let error = answer(limits(8)).unwrap_err().to_string();
        assert!(error.starts_with("it lends 4 CPUs, but the job needs 8: "), "{error}");
        assert!(error.ends_with("with \"mulo share --cpus\""), "{error}");
        assert!(answer(Limits { gpu: GpuUse::Required, ..limits(1) }).is_err());
        assert!(answer(Limits { results: Size::gigabytes(2), ..limits(1) }).is_err());
        let large = Needs { files: Size::gigabytes(2), ..unit_with(limits(1)) };
        assert!(queue.device_for(someone(1), &large).is_err());
    }

    #[test]
    fn libraries_need_the_permission_of_the_owner_and_whoever_wants_them_is_remembered() {
        let queue = queue();
        let name = |name: &str| name.parse::<LibraryName>().unwrap();
        let names = [name("einops"), name("timm")].into();
        let libraries = Some(Libraries { names, python: "python".into() });
        let unit = Needs { libraries, ..unit_with(limits(1)) };
        let allow = |names: &[&str]| {
            let libraries = names.iter().map(|allowed| name(allowed)).collect();
            queue.change_settings(Settings { libraries, hours: Hours::Never, ..settings() });
        };
        assert!(queue.device_for(someone(0), &unit).is_ok(), "our own jobs may bring anything");
        assert!(queue.wishes().is_empty());

        // The machine is not lent now, but its owner can already decide.
        allow(&["einops"]);
        let error = queue.device_for(someone(1), &unit).unwrap_err().to_string();
        assert!(error.contains("not allowed timm yet"), "{error}");
        assert_eq!(queue.wishes(), [(someone(1), name("timm"))].into());

        allow(&["einops", "timm"]);
        assert!(queue.wishes().is_empty());
        let error = queue.device_for(someone(1), &unit).unwrap_err().to_string();
        assert!(error.contains("not lending"), "{error}");
    }

    #[test]
    fn nobody_escapes_the_limits_by_asking_for_zero() {
        let queue = queue();
        for limits in [limits(0), Limits { memory: Size(0), ..limits(1) }] {
            assert!(queue.device_for(someone(1), &unit_with(limits)).is_err());
        }
    }
}
