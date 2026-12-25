//! Runs one work unit and collects its results.
//!
//! There are two runners: `docker` for real, and `fake` for tests that need
//! neither Docker nor PyTorch.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::job::{Needs, UnitFile, WorkUnit};
use crate::machine::Device;

pub mod docker;
pub mod fake;
mod image;
mod pip;
mod shelf;
mod unpack;

const LONGEST_LINE: usize = 500;

/// How a unit ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Outcome {
    Finished {
        results: Vec<UnitFile>,
        seconds: f64,
    },
    /// The unit itself went wrong: it crashed or broke one of its limits.
    Failed {
        reason: String,
    },
}

/// What a requester gets to know about the machine that will run its unit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineInfo {
    pub device: Device,
    /// Machines with the same text here produce identical results.
    pub kind: String,
    /// Billions of multiplications per second. Credit is speed times seconds.
    pub speed: f64,
}

#[async_trait]
pub trait Runner: Send + Sync {
    /// Runs a unit whose files are already in the store, and adds its results
    /// to the store. What the unit prints goes to `output`, line by line.
    ///
    /// Dropping the returned future stops the unit. Cancelling a job, losing
    /// the requester and shutting down all rely on this.
    async fn run(
        &self,
        unit: &WorkUnit,
        device: Device,
        output: mpsc::Sender<String>,
    ) -> Result<Outcome>;

    /// Describes this machine as seen by a unit with these needs, or explains
    /// why it cannot run it.
    fn describe(&self, needs: &Needs, device: Device) -> Result<MachineInfo>;

    /// Gets libraries from the Internet, for a job of our owner that uses this
    /// image. Returns the files that its units need to find, which are in the
    /// store. What there is to say in the meantime goes to `output`.
    async fn get_libraries(
        &self,
        libraries: &[String],
        image: &str,
        output: mpsc::Sender<String>,
    ) -> Result<Vec<UnitFile>>;

    /// Stops every unit that is still running, because the node is closing.
    async fn stop_everything(&self) -> Result<()>;
}

/// Prepares a line written by someone else's program to be shown. Without
/// this, special characters could take control of the terminal.
pub fn printable(line: &str) -> String {
    // Progress bars rewrite the same line: only their last state matters.
    let last_state = line.trim_end().rsplit('\r').next().unwrap_or_default();
    last_state.chars().filter(|letter| !letter.is_control()).take(LONGEST_LINE).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_cannot_take_control_of_the_terminal() {
        assert_eq!(printable("loss 0.5\x1b[2J\x07\n"), "loss 0.5[2J");
        assert_eq!(printable("\r 10%\r 20%\n"), " 20%");
        assert_eq!(printable(&"x".repeat(10_000)).len(), LONGEST_LINE);
    }
}
