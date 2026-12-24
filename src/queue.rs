//! Decides who uses this machine next.
//!
//! Requesters wait here for their turn. A turn is permission to run one work
//! unit on part of the machine.

use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use tokio::sync::Notify;

use crate::job::{GpuUse, Limits};
use crate::machine::Device;
use crate::net::NodeId;
use crate::quantity::Size;
use crate::settings::Settings;

pub struct Queue {
    settings: Settings,
    state: Mutex<State>,
    /// Rung whenever someone may have become next.
    changed: Notify,
}

#[derive(Default)]
struct State {
    waiting: Vec<Waiting>,
    last_ticket: u64,
    cpus_in_use: u32,
    memory_in_use: u64,
    gpu_in_use: bool,
}

struct Waiting {
    ticket: u64,
    limits: Limits,
    device: Device,
}

/// Permission to run one unit. Dropping it frees that part of the machine.
pub struct Turn {
    queue: Arc<Queue>,
    limits: Limits,
    pub device: Device,
}

/// A place in the queue, given up when dropped.
struct Place<'a> {
    queue: &'a Queue,
    ticket: u64,
}

impl Queue {
    pub fn new(settings: Settings) -> Arc<Queue> {
        Arc::new(Queue { settings, state: Mutex::default(), changed: Notify::new() })
    }

    /// Says which device would run a unit with these limits, or why this
    /// machine never will.
    pub fn device_for(&self, limits: &Limits) -> Result<Device> {
        let settings = &self.settings;
        // Docker takes a limit of zero for no limit at all.
        ensure!(
            limits.cpus > 0 && limits.memory > Size(0),
            "a job must say how many CPUs and how much memory it needs"
        );
        ensure!(
            limits.cpus <= settings.cpus,
            "it lends {} CPUs, but the job needs {}",
            settings.cpus,
            limits.cpus
        );
        ensure!(
            limits.memory <= settings.memory,
            "it lends {} of memory, but the job needs {}",
            settings.memory,
            limits.memory
        );
        ensure!(
            limits.timeout <= settings.longest_unit,
            "it lends itself for {} at most, but the job may need {}",
            settings.longest_unit,
            limits.timeout
        );
        ensure!(
            limits.results <= settings.cache,
            "it has room for {} of files, but the job may write {}",
            settings.cache,
            limits.results
        );
        ensure!(settings.gpu || limits.gpu != GpuUse::Required, "it lends no GPU");
        let use_gpu = settings.gpu && limits.gpu != GpuUse::Never;
        Ok(if use_gpu { Device::Cuda } else { Device::Cpu })
    }

    /// The same limits, reduced to what this machine lends.
    pub fn reduced_to_fit(&self, limits: &Limits) -> Limits {
        let settings = &self.settings;
        let gpu = match limits.gpu {
            GpuUse::Required => GpuUse::Preferred,
            other => other,
        };
        Limits {
            gpu,
            cpus: limits.cpus.min(settings.cpus),
            memory: limits.memory.min(settings.memory),
            timeout: limits.timeout.min(settings.longest_unit),
            results: limits.results.min(settings.cache),
        }
    }

    /// Waits until it is this requester's turn.
    pub async fn wait_for_turn(
        self: &Arc<Queue>,
        _requester: NodeId,
        limits: &Limits,
    ) -> Result<Turn> {
        let device = self.device_for(limits)?;
        let place = self.join(limits, device);
        loop {
            // Listen before looking, or we could miss a change in between.
            let changed = self.changed.notified();
            if self.is_next(place.ticket) {
                let turn = Turn { queue: self.clone(), limits: limits.clone(), device };
                self.state.lock().unwrap().occupy(&turn);
                return Ok(turn);
            }
            changed.await;
        }
    }

    fn join(&self, limits: &Limits, device: Device) -> Place<'_> {
        let mut state = self.state.lock().unwrap();
        state.last_ticket += 1;
        let ticket = state.last_ticket;
        state.waiting.push(Waiting { ticket, limits: limits.clone(), device });
        Place { queue: self, ticket }
    }

    /// The first in line may need more room than there is now. Nobody
    /// overtakes it, or a large unit could wait forever.
    fn is_next(&self, ticket: u64) -> bool {
        let state = self.state.lock().unwrap();
        let first = state.waiting.first();
        first.is_some_and(|first| first.ticket == ticket && self.has_room_for(first, &state))
    }

    fn has_room_for(&self, unit: &Waiting, state: &State) -> bool {
        let cpus = state.cpus_in_use + unit.limits.cpus;
        let memory = state.memory_in_use + unit.limits.memory.0;
        cpus <= self.settings.cpus
            && Size(memory) <= self.settings.memory
            && !(unit.device == Device::Cuda && state.gpu_in_use)
    }
}

impl State {
    fn occupy(&mut self, turn: &Turn) {
        self.cpus_in_use += turn.limits.cpus;
        self.memory_in_use += turn.limits.memory.0;
        self.gpu_in_use |= turn.device == Device::Cuda;
    }

    fn free(&mut self, turn: &Turn) {
        self.cpus_in_use -= turn.limits.cpus;
        self.memory_in_use -= turn.limits.memory.0;
        self.gpu_in_use &= turn.device != Device::Cuda;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.queue.state.lock().unwrap().free(self);
        self.queue.changed.notify_waiters();
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut state = self.queue.state.lock().unwrap();
        state.waiting.retain(|waiting| waiting.ticket != self.ticket);
        drop(state);
        self.queue.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use futures_util::{FutureExt, poll};

    use super::*;
    use crate::quantity::TimeSpan;

    fn queue_lending(cpus: u32) -> Arc<Queue> {
        Queue::new(Settings {
            name: "worker".into(),
            cpus,
            memory: Size::gigabytes(8),
            gpu: false,
            longest_unit: TimeSpan::minutes(60),
            cache: Size::gigabytes(1),
            images: BTreeMap::new(),
        })
    }

    fn unit_with(cpus: u32) -> Limits {
        Limits { cpus, memory: Size::gigabytes(1), ..Default::default() }
    }

    fn somebody() -> NodeId {
        iroh::SecretKey::generate().public()
    }

    #[tokio::test]
    async fn units_run_together_as_long_as_there_is_room() {
        let (queue, unit) = (queue_lending(4), unit_with(2));
        let first = queue.wait_for_turn(somebody(), &unit).await.unwrap();
        let _second = queue.wait_for_turn(somebody(), &unit).await.unwrap();
        let mut third = Box::pin(queue.wait_for_turn(somebody(), &unit));
        assert!(poll!(&mut third).is_pending());
        drop(first);
        assert!(poll!(&mut third).is_ready());
    }

    #[tokio::test]
    async fn small_units_do_not_overtake_a_large_one_that_is_waiting() {
        let (queue, small, large) = (queue_lending(4), unit_with(2), unit_with(4));
        let running = queue.wait_for_turn(somebody(), &small).await.unwrap();
        let mut large = Box::pin(queue.wait_for_turn(somebody(), &large));
        assert!(poll!(&mut large).is_pending());
        // Two CPUs are free, but the large unit was here before.
        assert!(queue.wait_for_turn(somebody(), &small).now_or_never().is_none());
        drop(running);
        assert!(poll!(&mut large).is_ready());
    }

    #[test]
    fn a_unit_that_needs_too_much_is_refused_with_the_reason() {
        let queue = queue_lending(4);
        let error = queue.device_for(&unit_with(8)).unwrap_err();
        assert_eq!(error.to_string(), "it lends 4 CPUs, but the job needs 8");
        let on_a_gpu = Limits { gpu: GpuUse::Required, ..unit_with(1) };
        assert!(queue.device_for(&on_a_gpu).is_err());
        let with_huge_results = Limits { results: Size::gigabytes(2), ..unit_with(1) };
        assert!(queue.device_for(&with_huge_results).is_err());
    }

    #[test]
    fn nobody_escapes_the_limits_by_asking_for_zero() {
        let queue = queue_lending(4);
        assert!(queue.device_for(&unit_with(0)).is_err());
        assert!(queue.device_for(&Limits { memory: Size(0), ..unit_with(1) }).is_err());
    }
}
