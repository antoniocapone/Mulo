//! Uses other machines: one work unit as the requester sees it.
//!
//! `worker.rs` is the other side of the same conversation.

use std::fmt;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use tokio::time::{Instant, timeout};

use crate::job::{Limits, Needs, UnitFile, WorkUnit};
use crate::net::protocol::{Conversation, Message, NoRoom, TakenBack, instead_of_an_answer};
use crate::net::speed::Meter;
use crate::net::{self, NodeId};
use crate::reduce::Outline;
use crate::results;
use crate::runner::{MachineInfo, Outcome, Took};
use crate::screen::Update;
use crate::store::{Reservation, Store};
use crate::text::{printable, printable_lines};

/// How much longer than its limit a unit may seem to take, because of the time
/// to start it and to hear from it.
pub const DELAYS: Duration = Duration::from_secs(60);
/// Files that travel for longer than this make people wonder what is going on.
const TIME_TO_WONDER: Duration = Duration::from_secs(5);
/// How long to wait before saying again how the files are doing.
const TIME_BETWEEN_REPORTS: Duration = Duration::from_secs(30);

/// A worker is ready to run one unit for us, or has done so and waits to be
/// paid. Dropping this ends the conversation with it.
pub struct GrantedTurn {
    pub worker: NodeId,
    pub machine: MachineInfo,
    pub ready_since: Instant,
    conversation: Conversation,
}

/// What a worker answers when we ask it for something.
pub enum Answer<T> {
    Yes(T),
    /// This worker cannot run such a unit, for this reason.
    No(String),
}

/// What happens to a unit that we have given to a worker.
pub enum News {
    /// The worker has all the files, and the unit is running.
    Started,
    /// This is new on the screen of the unit.
    Printed(Update),
    /// The files of the unit have been travelling for long, and this is how it goes.
    Files(String),
}

/// What a worker gave back for a unit. The files are in our store.
#[derive(Clone, Default)]
pub struct Delivery {
    pub results: Vec<UnitFile>,
    /// How much work it took, in billions of multiplications.
    pub work: f64,
    pub took: Took,
    /// What its state is like, if it has to be averaged with others.
    pub outline: Option<Outline>,
    /// Keeps the files in the store.
    _kept: Option<Arc<Reservation>>,
}

impl Delivery {
    /// The result with this name.
    pub fn find(&self, name: &str) -> Option<&UnitFile> {
        self.results.iter().find(|file| file.path == name)
    }

    /// The files are saved elsewhere, so they can make room for others.
    pub fn leave_the_store(&mut self) {
        self._kept = None;
    }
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
    /// The files of other units leave no room there for those of this one.
    NoRoom,
}

/// Asks a worker for a turn and waits for it, which may take long if others
/// come first.
pub async fn ask_for_turn(
    worker: NodeId,
    mut conversation: Conversation,
    needs: &Needs,
) -> Result<Answer<GrantedTurn>> {
    conversation.say(&Message::AskForTurn(needs.clone())).await?;
    match conversation.hear().await? {
        Message::YourTurn(machine) => {
            machine.check()?;
            let ready_since = Instant::now();
            Ok(Answer::Yes(GrantedTurn { worker, machine, ready_since, conversation }))
        }
        Message::Refuse { reason } => Ok(Answer::No(printable(&reason))),
        other => Err(instead_of_an_answer(other)),
    }
}

impl GrantedTurn {
    /// Runs a unit on the worker and brings its results into our store.
    /// `tell` hears what happens in the meantime.
    pub async fn run(
        &mut self,
        unit: &WorkUnit,
        store: &Arc<Store>,
        mut tell: impl FnMut(News),
    ) -> Result<Delivery, Failure> {
        let started = Instant::now();
        let traffic = self.conversation.traffic.clone();
        self.conversation.say(&Message::Run(Box::new(unit.clone()))).await?;
        let send = self.conversation.hand_over(&unit.files, store);
        follow(send, "sending files", &traffic.sending, &mut tell).await?;
        match self.conversation.hear_soon().await? {
            Message::Started => tell(News::Started),
            other => return Err(instead_of_an_answer(other).into()),
        }

        let limits = &unit.needs.limits;
        let time = limits.timeout.as_duration() + DELAYS;
        let outcome = timeout(time, self.wait_for_the_end(&mut tell))
            .await
            .map_err(|_| anyhow!("it took much longer than allowed"))??;
        let (results, took) = match outcome {
            Outcome::Finished { results, took } => (results, took),
            Outcome::Failed { reason, .. } => {
                return Err(Failure::Unit(printable_lines(&reason)));
            }
        };

        // Nobody can have worked for longer than we have waited.
        let seconds = took.seconds.min(started.elapsed().as_secs_f64());
        let took = (&self.machine, Took { seconds, ..took });
        Ok(receive(results, took, limits, store, &mut self.conversation, tell).await?)
    }

    /// Tells the worker that its results are good.
    pub async fn accept(mut self, credits: f64) -> Result<()> {
        self.conversation.say(&Message::Accept { credits }).await
    }

    /// Tells the worker that its results are wrong. An honest owner will want
    /// to know that the machine has a problem.
    pub async fn refuse_to_pay(mut self, reason: String) -> Result<()> {
        self.conversation.say(&Message::Refuse { reason }).await
    }

    async fn wait_for_the_end(&mut self, mut tell: impl FnMut(News)) -> Result<Outcome> {
        loop {
            match self.conversation.hear().await? {
                // The worker may be anyone: never trust what it wants to show.
                Message::Screen(update) => tell(News::Printed(update.made_safe())),
                // Earlier versions only pass on the lines that have ended.
                Message::Output(line) => {
                    let update = Update { lines: vec![line], ..Default::default() };
                    tell(News::Printed(update.made_safe()));
                }
                Message::Ended(outcome) => return Ok(outcome),
                other => return Err(instead_of_an_answer(other)),
            }
        }
    }
}

/// Brings the results of a unit into our store, and makes sure that they are of a kind that
/// we accept. The worker says on which machine it ran, and how much of it the unit
/// took.
pub async fn receive(
    results: Vec<UnitFile>,
    (machine, took): (&MachineInfo, Took),
    limits: &Limits,
    store: &Arc<Store>,
    conversation: &mut Conversation,
    tell: impl FnMut(News),
) -> Result<Delivery> {
    results::check(&results, limits.results)?;
    let kept = Some(Arc::new(store.reserve(&results)?));
    let traffic = conversation.traffic.clone();
    let transfer = conversation.fetch_missing(&results, store);
    follow(transfer, "receiving results", &traffic.receiving, tell).await?;
    results::refuse_hidden_code(&results, store)?;
    // It may say something absurd.
    let seconds = took.seconds.min(limits.timeout.as_duration().as_secs_f64()).max(0.0);
    let memory = took.memory.map(|memory| memory.min(limits.memory));
    let took = Took { seconds, memory, ..took };
    let work = seconds * machine.speed;
    Ok(Delivery { results, work, took, outline: None, _kept: kept })
}

/// Waits for files to travel. If they take long, says how much is left, and how
/// fast they go.
async fn follow<T>(
    transfer: impl Future<Output = T>,
    what: &str,
    meter: &Meter,
    mut tell: impl FnMut(News),
) -> T {
    let mut transfer = pin!(transfer);
    let mut time = TIME_TO_WONDER;
    loop {
        if let Ok(result) = timeout(time, &mut transfer).await {
            return result;
        }
        // Nothing travels yet if the worker is receiving the files of others.
        if let Some(progress) = meter.progress() {
            tell(News::Files(format!("{what}, {progress}")));
            time = TIME_BETWEEN_REPORTS;
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Unit(reason) => write!(text, "{reason}"),
            Failure::Worker(error) => write!(text, "{error:#}"),
            Failure::TakenBack => TakenBack.fmt(text),
            Failure::NoRoom => NoRoom.fmt(text),
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Failure {
        if error.is::<TakenBack>() || net::means_goodbye(&error) {
            Failure::TakenBack
        } else if error.is::<NoRoom>() {
            Failure::NoRoom
        } else {
            Failure::Worker(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Device;
    use crate::quantity::Size;
    use crate::round::tests::someone;

    fn needs() -> Needs {
        let limits = Limits::default();
        Needs { image: "torch".into(), libraries: None, files: Size(0), limits }
    }

    /// Also returns the side of the worker.
    async fn answer_of_a_worker_with(speed: f64) -> (Result<Answer<GrantedTurn>>, Conversation) {
        let (needs, (ours, mut theirs)) = (needs(), Conversation::within_this_node());
        let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed };
        let answer = async {
            assert!(matches!(theirs.hear().await.unwrap(), Message::AskForTurn(_)));
            theirs.say(&Message::YourTurn(machine)).await.unwrap();
        };
        let (answer, ()) = tokio::join!(ask_for_turn(someone(1), ours, &needs), answer);
        (answer, theirs)
    }

    /// Credit is speed multiplied by time, and nonsense would spoil the ledger.
    #[tokio::test]
    async fn a_worker_cannot_claim_an_absurd_speed() {
        for speed in [0.0, -5.0, f64::NAN, f64::INFINITY, 1e308] {
            assert!(answer_of_a_worker_with(speed).await.0.is_err(), "{speed}");
        }
        assert!(answer_of_a_worker_with(50_000.0).await.0.is_ok());
    }

    #[tokio::test]
    async fn a_worker_cannot_say_that_a_unit_took_more_than_it_could() {
        let folder = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(folder.path().into(), Size::gigabytes(1)).unwrap());
        let (answer, mut theirs) = answer_of_a_worker_with(1.0).await;
        let Ok(Answer::Yes(mut turn)) = answer else { panic!("it gives us no turn") };
        let (job, run, files) = ("job".into(), Vec::new(), [].into());
        let (needs, errand) = (needs(), None);
        let unit =
            WorkUnit { job, unit: 0, units: 1, round: 0, seed: 0, needs, run, files, errand };

        let memory = Some(Size::gigabytes(999));
        let absurd = Outcome::Finished {
            results: Vec::new(),
            took: Took { seconds: 1e6, memory, gpu_memory: None },
        };
        let worker = async {
            assert!(matches!(theirs.hear().await.unwrap(), Message::Run(_)));
            theirs.fetch_missing(&[], &store).await.unwrap();
            theirs.say(&Message::Started).await.unwrap();
            theirs.say(&Message::Ended(absurd)).await.unwrap();
            theirs.hand_over(&[], &store).await.unwrap();
        };
        let (delivery, ()) = tokio::join!(turn.run(&unit, &store, |_| {}), worker);
        let delivery = delivery.ok().unwrap();
        assert!(delivery.took.seconds < 60.0 && delivery.work < 60.0, "{}", delivery.took.seconds);
        assert_eq!(delivery.took.memory, Some(unit.needs.limits.memory));
    }
}
