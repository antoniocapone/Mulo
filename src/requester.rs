//! Uses other machines: one work unit as the requester sees it.
//!
//! `worker.rs` is the other side of the same conversation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};

use crate::job::{Needs, UnitFile, WorkUnit};
use crate::net::protocol::{Conversation, Message, TakenBack, instead_of_an_answer};
use crate::net::{self, NodeId};
use crate::payment::SignedReceipt;
use crate::results;
use crate::runner::{MachineInfo, Outcome, printable};
use crate::store::{Reservation, Store};

/// How much longer than its limit a unit may seem to take, because of the time
/// to start it and to hear from it.
const DELAYS: Duration = Duration::from_secs(60);
/// Far more than any machine can do, in billions of multiplications per second.
const TOO_FAST: f64 = 1e6;

/// A worker is ready to run one unit for us, or has done so and waits to be
/// paid. Dropping this ends the conversation with it.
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
    /// The owner of the worker has taken it back, or has stopped its node.
    TakenBack,
}

/// Asks a worker for a turn and waits for it, which may take long if others
/// come first.
pub async fn ask_for_turn(
    worker: NodeId,
    mut conversation: Conversation,
    needs: &Needs,
) -> Result<Answer> {
    conversation.say(&Message::AskForTurn(needs.clone())).await?;
    match conversation.hear().await? {
        Message::YourTurn(machine) => {
            let is_possible = machine.speed > 0.0 && machine.speed < TOO_FAST;
            ensure!(is_possible, "it says that its speed is {}", machine.speed);
            Ok(Answer::Granted(GrantedTurn { worker, machine, conversation }))
        }
        Message::Refuse { reason } => Ok(Answer::Refused(printable(&reason))),
        other => Err(instead_of_an_answer(other)),
    }
}

impl GrantedTurn {
    /// Runs a unit on the worker and brings its results into our store.
    /// `show` receives the lines that the unit prints.
    pub async fn run(
        &mut self,
        unit: &WorkUnit,
        store: &Store,
        show: impl Fn(String),
    ) -> Result<Delivery, Failure> {
        let started = Instant::now();
        self.conversation.say(&Message::Run(Box::new(unit.clone()))).await?;
        self.conversation.hand_over(&unit.files, store).await?;

        let limits = &unit.needs.limits;
        let time = limits.timeout.as_duration() + DELAYS;
        let outcome = tokio::time::timeout(time, self.wait_for_the_end(show))
            .await
            .map_err(|_| anyhow!("it took much longer than allowed"))??;
        let (results, seconds) = match outcome {
            Outcome::Finished { results, seconds } => (results, seconds),
            Outcome::Failed { reason } => return Err(Failure::Unit(reason)),
        };

        results::check(&results, limits.results)?;
        let kept = Some(Arc::new(store.reserve(&results)?));
        self.conversation.fetch_missing(&results, store).await?;
        results::refuse_hidden_code(&results, store)?;
        // Nobody can have worked for longer than we have waited.
        let seconds = seconds.min(started.elapsed().as_secs_f64()).max(0.0);
        Ok(Delivery { results, work: seconds * self.machine.speed, _kept: kept })
    }

    /// Tells the worker that its results are good.
    pub async fn pay(mut self, receipt: SignedReceipt) -> Result<()> {
        self.conversation.say(&Message::Receipt(receipt)).await
    }

    /// Tells the worker that its results are wrong. An honest owner will want
    /// to know that the machine has a problem.
    pub async fn refuse_to_pay(mut self, reason: String) -> Result<()> {
        self.conversation.say(&Message::Refuse { reason }).await
    }

    async fn wait_for_the_end(&mut self, show: impl Fn(String)) -> Result<Outcome> {
        loop {
            match self.conversation.hear().await? {
                // The worker may be anyone: never trust what it wants to show.
                Message::Output(line) => show(printable(&line)),
                Message::Ended(outcome) => return Ok(outcome),
                other => return Err(instead_of_an_answer(other)),
            }
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Failure {
        if error.is::<TakenBack>() || net::means_goodbye(&error) {
            Failure::TakenBack
        } else {
            Failure::Worker(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::Limits;
    use crate::machine::Device;
    use crate::quantity::Size;
    use crate::round::tests::someone;

    async fn answer_of_a_worker_with(speed: f64) -> Result<Answer> {
        let (ours, mut theirs) = Conversation::within_this_node();
        let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed };
        let (files, limits) = (Size(0), Limits::default());
        let needs = Needs { image: "torch".into(), libraries: None, files, limits };
        let turn = Message::YourTurn(machine);
        let (answer, said) =
            tokio::join!(ask_for_turn(someone(1), ours, &needs), theirs.say(&turn));
        said.unwrap();
        answer
    }

    /// Credit is speed multiplied by time, and nonsense would spoil the ledger.
    #[tokio::test]
    async fn a_worker_cannot_claim_an_absurd_speed() {
        for speed in [0.0, -5.0, f64::NAN, f64::INFINITY, 1e308] {
            assert!(answer_of_a_worker_with(speed).await.is_err(), "{speed}");
        }
        assert!(answer_of_a_worker_with(50_000.0).await.is_ok());
    }
}
