//! Runs one work unit and collects its results.
//!
//! There are two runners: `docker` for real, and `fake` for tests that need
//! neither Docker nor PyTorch.

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::job::{Needs, Program, UnitFile, WorkUnit};
use crate::machine::Device;
use crate::quantity::Size;
use crate::screen::Screen;

mod disk;
pub mod docker;
pub mod fake;
mod image;
mod pip;
mod shelf;
mod unpack;

/// How a unit ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Outcome {
    Finished {
        results: Vec<UnitFile>,
        #[serde(flatten)]
        took: Took,
    },
    /// The unit itself went wrong: it crashed or broke one of its limits.
    Failed {
        reason: String,
        /// Whether it was stopped because it took too much memory. Only the machine where it
        /// ran knows this.
        #[serde(skip)]
        was_killed: bool,
    },
}

/// How much of a machine a unit has used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Took {
    pub seconds: f64,
    /// The most that it held at the same time, if somebody has measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Size>,
    /// The same for the memory of the GPU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory: Option<Size>,
}

impl Outcome {
    pub fn failed(reason: impl Into<String>) -> Outcome {
        Outcome::Failed { reason: reason.into(), was_killed: false }
    }
}

/// What a requester gets to know about the machine that will run its unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineInfo {
    pub device: Device,
    /// Machines with the same text here produce identical results.
    pub kind: String,
    /// Billions of multiplications per second. Credit is speed times seconds.
    pub speed: f64,
}

/// Far more than any machine can do, in billions of multiplications per second.
const TOO_FAST: f64 = 1e6;
/// Units that run side by side slow each other down, even if each has processors of its
/// own. Every neighbour makes a unit last longer by this part of its time. We measured it
/// with a U-Net on a laptop: two at once took 1.5 times as long as one alone, and three
/// 2.1 times.
pub const SLOWDOWN: f64 = 0.5;

impl MachineInfo {
    /// Fails if a machine says something absurd about itself.
    pub fn check(&self) -> Result<()> {
        let is_possible = self.speed > 0.0 && self.speed < TOO_FAST;
        ensure!(is_possible, "it says that its speed is {}", self.speed);
        Ok(())
    }
}

#[async_trait]
pub trait Runner: Send + Sync {
    /// Runs a unit whose files are already in the store, and adds its results
    /// to the store. What the unit prints appears on the screen.
    ///
    /// Dropping the returned future stops the unit. Cancelling a job, losing
    /// the requester and shutting down all rely on this.
    async fn run(&self, unit: &WorkUnit, device: Device, screen: &Screen) -> Result<Outcome>;

    /// Describes this machine as seen by a unit with these needs, or explains
    /// why it cannot run it.
    fn describe(&self, needs: &Needs, device: Device) -> Result<MachineInfo>;

    /// Gets from the Internet the libraries of a job of our owner. Returns the
    /// files that its units need to find, which are in the store. What there is to
    /// say in the meantime goes to `output`.
    async fn get_libraries(
        &self,
        job: &Program,
        output: mpsc::Sender<String>,
    ) -> Result<Vec<UnitFile>>;

    /// The same files, if an earlier job has got them already.
    fn libraries_at_hand(&self, job: &Program) -> Option<Vec<UnitFile>>;

    /// Stops every unit that is still running, because the node is closing.
    async fn stop_everything(&self) -> Result<()>;
}
