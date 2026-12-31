//! Keeps count of what a job has asked of each machine, and of what they get for it.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;

use crate::audit::Opinion;
use crate::experience::Experience;
use crate::job::total_size;
use crate::jobs::Job;
use crate::net::NodeId;
use crate::node::Node;
use crate::price::Price;
use crate::quantity::{TimeSpan, count};
use crate::requester::Delivery;
use crate::runner::Took;

pub struct Tally {
    node: Arc<Node>,
    job: Arc<Job>,
    /// How much a unit asks of each machine, also from earlier attempts.
    pub experience: Experience,
    /// What the units of this job are worth.
    price: Price,
    /// The most that a unit has taken, to compare it with its limits.
    most: Took,
    /// What the other machines did for this job.
    helpers: BTreeMap<NodeId, Help>,
}

#[derive(Default)]
struct Help {
    units: u32,
    /// How many of them another machine repeated, with the same result.
    confirmed: u32,
    credits: f64,
}

impl Tally {
    pub fn new(node: Arc<Node>, job: Arc<Job>) -> Tally {
        // Without it, the job only needs more time to find out where it should go.
        let units = job.manifest.units_per_round();
        let experience = Experience::with(&node.jobs, &job.path, units).unwrap_or_default();
        Tally {
            node,
            job,
            experience,
            price: Price::default(),
            most: Took::default(),
            helpers: BTreeMap::new(),
        }
    }

    /// Takes note of a unit that a machine has done.
    pub fn count(&mut self, worker: NodeId, delivery: &Delivery) {
        self.experience.learn(worker, delivery.work, total_size(&delivery.results));
        let (most, took) = (self.most, delivery.took);
        self.most = Took {
            seconds: most.seconds.max(took.seconds),
            memory: most.memory.max(took.memory),
            gpu_memory: most.gpu_memory.max(took.gpu_memory),
        };
        if worker == self.node.id {
            self.price.learn(delivery.work, true);
        } else {
            self.helpers.entry(worker).or_default().units += 1;
        }
    }

    /// Another machine has found the same result as this one.
    pub fn count_confirmed(&mut self, worker: NodeId) -> Result<()> {
        self.node.ledger.record_confirmed(worker)?;
        self.helpers.entry(worker).or_default().confirmed += 1;
        Ok(())
    }

    /// Nothing that this machine did counts any more.
    pub fn leave_out(&mut self, worker: NodeId) {
        self.helpers.remove(&worker);
    }

    /// What a unit is worth, as far as we know.
    pub fn price(&self) -> f64 {
        self.price.now()
    }

    /// The results of another machine are good, so what they took tells something about the
    /// price. All those of the same moment count before anyone is paid.
    pub fn learn_price(&mut self, work: f64) {
        self.price.learn(work, false);
    }

    /// Writes down what we owe a machine for so many units. Returns how much it is.
    pub fn pay(&mut self, worker: NodeId, units: u32) -> Result<f64> {
        let credits = self.price.now() * f64::from(units);
        self.node.ledger.record_received(worker, credits)?;
        self.helpers.entry(worker).or_default().credits += credits;
        Ok(credits)
    }

    /// Counts what a machine has done without us, one unit after the other, and pays for it.
    /// Returns how much it is.
    pub fn count_and_pay(&mut self, worker: NodeId, done: &[(u32, Opinion)]) -> Result<f64> {
        for (_, opinion) in done {
            self.count(worker, &opinion.delivery);
            self.learn_price(opinion.delivery.work);
        }
        self.pay(worker, done.len() as u32)
    }

    /// Says what the other machines did for this job.
    pub fn tell_who_helped(&self) {
        for (worker, Help { units, confirmed, credits }) in &self.helpers {
            let (name, units) = (self.node.name_of(*worker), count(*units, "unit"));
            self.job.progress.tell(format!(
                "{name}: {units}, {confirmed} confirmed by another machine, for {credits:.0} \
                 credits"
            ));
        }
    }

    /// Says how much of its limits the job has needed, for whoever has to write those
    /// of the next one.
    pub fn tell_what_units_took(&self) {
        let limits = &self.job.manifest.limits;
        let Took { seconds, memory, gpu_memory } = self.most;
        if seconds > 0.0 {
            let time = TimeSpan((seconds.round() as u64).max(1));
            let memory = memory.map_or_else(String::new, |memory| {
                format!(", nor more than {} of memory, of {}", memory.in_words(), limits.memory)
            });
            let gpu_memory = gpu_memory.map_or_else(String::new, |memory| {
                let limit = limits.gpu_memory.map(|limit| format!(", of {limit}"));
                format!(
                    ", nor more than {} of the GPU's{}",
                    memory.in_words(),
                    limit.unwrap_or_default()
                )
            });
            self.job.progress.tell(format!(
                "no unit took more than {}, of the {} that it could{memory}{gpu_memory}",
                time.in_words(),
                limits.timeout
            ));
        }
    }
}
