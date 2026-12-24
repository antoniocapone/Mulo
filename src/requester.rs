//! Uses other machines: one work unit as the requester sees it.
//!
//! `worker.rs` is the other side of the same conversation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};

use crate::job::{Limits, UnitFile, WorkUnit};
use crate::net::NodeId;
use crate::net::protocol::{Conversation, Message};
use crate::results;
use crate::runner::{MachineInfo, Outcome, printable};
use crate::store::{Reservation, Store};

/// How much longer than its limit a unit may seem to take, because of the time
/// to start it and to hear from it.
const DELAYS: Duration = Duration::from_secs(60);

/// A worker is ready to run one unit for us.
pub struct GrantedTurn {
    pub worker: NodeId,
    pub machine: MachineInfo,
    conversation: Conversation,
}

pub enum Answer {
    Granted(GrantedTurn),
    /// This worker cannot run such a unit, for this reason.
    Refused(String),
}

/// What a worker gave back for a unit. The files are in our store.
#[derive(Clone, Default)]
pub struct Delivery {
    pub results: Vec<UnitFile>,
    /// How much work it took, in billions of multiplications.
    pub work: f64,
    /// Keeps the files in the store.
    _kept: Option<Arc<Reservation>>,
}

/// Why there are no results.
#[derive(Debug)]
pub enum Failure {
    /// The unit itself went wrong, and would most likely do so elsewhere too.
    Unit(String),
    /// The worker left, or gave back something that we cannot accept.
    Worker(anyhow::Error),
}

/// Asks a worker for a turn and waits for it, which may take long if others
/// come first.
pub async fn ask_for_turn(
    worker: NodeId,
    mut conversation: Conversation,
    image: &str,
    limits: &Limits,
) -> Result<Answer> {
    let request = Message::AskForTurn { image: image.to_owned(), limits: limits.clone() };
    conversation.say(&request).await?;
    match conversation.hear().await? {
        Message::YourTurn(machine) => {
            ensure!(machine.speed.is_finite() && machine.speed > 0.0, "its speed makes no sense");
            Ok(Answer::Granted(GrantedTurn { worker, machine, conversation }))
        }
        Message::Refuse { reason } => Ok(Answer::Refused(printable(&reason))),
        _ => Err(out_of_place()),
    }
}

impl GrantedTurn {
    /// Runs a unit on the worker and brings its results into our store.
    /// `show` receives the lines that the unit prints.
    pub async fn run(
        mut self,
        unit: &WorkUnit,
        store: &Store,
        show: impl Fn(String),
    ) -> Result<Delivery, Failure> {
        let started = Instant::now();
        self.conversation.say(&Message::Run(Box::new(unit.clone()))).await?;
        self.conversation.hand_over(&unit.files, store).await?;

        let time = unit.limits.timeout.as_duration() + DELAYS;
        let outcome = tokio::time::timeout(time, self.wait_for_the_end(show))
            .await
            .map_err(|_| anyhow!("it took much longer than allowed"))??;
        let (results, seconds) = match outcome {
            Outcome::Finished { results, seconds } => (results, seconds),
            Outcome::Failed { reason } => return Err(Failure::Unit(reason)),
        };

        results::check(&results, unit.limits.results)?;
        let kept = Some(Arc::new(store.reserve(&results)?));
        self.conversation.fetch_missing(&results, store).await?;
        results::refuse_hidden_code(&results, store)?;
        // Nobody can have worked for longer than we have waited.
        let seconds = seconds.min(started.elapsed().as_secs_f64()).max(0.0);
        Ok(Delivery { results, work: seconds * self.machine.speed, _kept: kept })
    }

    async fn wait_for_the_end(&mut self, show: impl Fn(String)) -> Result<Outcome> {
        loop {
            match self.conversation.hear().await? {
                // The worker may be anyone: never trust what it wants to show.
                Message::Output(line) => show(printable(&line)),
                Message::Ended(outcome) => return Ok(outcome),
                Message::Refuse { reason } => return Err(anyhow!(printable(&reason))),
                _ => return Err(out_of_place()),
            }
        }
    }
}

fn out_of_place() -> anyhow::Error {
    anyhow!("it said something out of place")
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Failure {
        Failure::Worker(error)
    }
}
