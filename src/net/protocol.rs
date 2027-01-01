//! What nodes say to each other: mostly a requester and a worker, about one work
//! unit.
//!
//! `docs/protocol.md` shows a whole conversation. A message is JSON preceded by
//! its length. Files follow the message that asks for them, as they are.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, timeout};
use tokio_util::io::InspectReader;

use super::speed::Traffic;
use crate::errands::RoundDone;
use crate::job::{Needs, UnitFile, WorkUnit, total_size};
use crate::net;
use crate::offers::Offer;
use crate::receipt::SignedReceipt;
use crate::runner::{MachineInfo, Outcome};
use crate::screen::Update;
use crate::statistics::Description;
use crate::store::{FileHash, Store};
use crate::text::printable;

/// Enough for a unit with a hundred thousand files.
const LONGEST_MESSAGE: usize = 16 << 20;
/// How long to wait for a node that should answer at once. Without a limit, one
/// that is stuck would keep a machine busy, or a job waiting, forever.
const PATIENCE: Duration = Duration::from_secs(60);
/// How long to wait for a node that has stopped listening to say why.
const TIME_TO_SAY_WHY: Duration = Duration::from_secs(1);
/// Files that travel more slowly than this, in bytes per second, are given up.
const SLOWEST_TRANSFER: u64 = 500_000;

#[derive(Debug, Serialize, Deserialize)]
pub enum Message {
    /// Requester: I have a unit that needs this. Tell me when it is my turn.
    AskForTurn(Needs),
    /// Worker: this machine cannot help you. Requester: your results are wrong.
    Refuse { reason: String },
    /// Worker: it is your turn, on this machine.
    YourTurn(MachineInfo),
    /// Requester: run this.
    Run(Box<WorkUnit>),
    /// Whoever was just told about some files: I do not have these.
    SendFiles(Vec<FileHash>),
    /// Worker: I have all the files, so the unit starts now.
    Started,
    /// Worker: this is new on the screen of the unit.
    Screen(Update),
    /// Worker: the unit ended, and this is how.
    Ended(Outcome),
    /// Worker: my owner has taken this machine back, so I have stopped.
    TakenBack,
    /// Worker: the files of other units leave no room for yours, for now.
    NoRoom,
    /// Requester: your results are good, and this is what they are worth.
    Accept { credits: f64 },
    /// Whoever wants to know what others did for us: show me your receipts after
    /// this number, and then the new ones.
    ShowReceipts { after: u32 },
    /// The answer, as often as there are more.
    Receipts(Vec<SignedReceipt>),
    /// Whoever wants to know more about a machine: say what it is, and how busy.
    DescribeMachine,
    /// The answer.
    Description(Box<Description>),
    /// Whoever wants to know how fast the line is: let us test it.
    TestLine,
    /// The answer, once nothing else is in the way.
    Ready,
    /// Whoever measures: send me this many bytes, whatever they are.
    SendBytes(u64),
    /// Whoever has measured: this is how many of them arrive in a second.
    Measured { speed: u64 },
    /// Whoever has a unit that needs this: what could your machine do for it?
    AskForOffer(Needs),
    /// The answer, unless it is a refusal.
    Offer(Offer),
    /// Requester: which of my trainings do you keep?
    ShowErrands,
    /// Worker: those with these names.
    Errands(Vec<String>),
    /// Requester: of these I only want those that follow, in this order.
    KeepErrands(Vec<String>),
    /// Requester: this has to wait for its turn on your machine. Take its files, and if I
    /// am away by then, do it.
    LeaveErrand(Box<WorkUnit>),
    /// Worker: I have them all, and I will.
    ErrandKept,
    /// Requester: what have you done of this job since I went away? I have all the rounds
    /// before this one, or units if it has no rounds. If you have taken its inputs from
    /// other jobs of mine, it has to be these `files` that it began with.
    Collect {
        job: String,
        from: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<FileHash>,
    },
    /// Worker: this round is running on this machine, and you can follow it as usual.
    StillRunning { round: u32, machine: MachineInfo },
    /// Worker: these rounds are done, and you can ask for the files of one after the other.
    /// If I could not do more, this was the problem.
    Rounds {
        done: Vec<RoundDone>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<String>,
    },
}

/// The error of a requester whose unit was stopped by the owner of the worker.
/// Nothing went wrong.
#[derive(Debug)]
pub struct TakenBack;

/// The error of a requester whose worker has no room for one more unit, for now.
/// Nothing went wrong here either.
#[derive(Debug)]
pub struct NoRoom;

/// One side of a conversation. When either side drops its own, the other side
/// notices, whatever it was doing.
pub struct Conversation {
    from: Box<dyn AsyncRead + Send + Unpin>,
    to: Box<dyn AsyncWrite + Send + Unpin>,
    /// Measures the files that travel between the two sides.
    pub traffic: Arc<Traffic>,
    /// Whether something was left halfway. The other side would take whatever
    /// follows for the rest of it.
    is_interrupted: bool,
}

impl Conversation {
    pub fn new(
        from: impl AsyncRead + Send + Unpin + 'static,
        to: impl AsyncWrite + Send + Unpin + 'static,
        traffic: Arc<Traffic>,
    ) -> Conversation {
        let (from, to) = (Box::new(from), Box::new(to));
        Conversation { from, to, traffic, is_interrupted: false }
    }

    /// Both sides of a conversation that never leaves this computer.
    pub fn within_this_node() -> (Conversation, Conversation) {
        let (one, other) = io::duplex(64 * 1024);
        let (from, to) = io::split(one);
        let (other_from, other_to) = io::split(other);
        let ours = Conversation::new(from, to, Arc::default());
        (ours, Conversation::new(other_from, other_to, Arc::default()))
    }

    pub async fn say(&mut self, message: &Message) -> Result<()> {
        let text = serde_json::to_vec(message)?;
        ensure!(text.len() <= LONGEST_MESSAGE, "this unit has too many files to describe");
        ensure!(!self.is_interrupted, "what came before this message was left halfway");
        // Whoever is waiting for this may give up at any moment.
        self.is_interrupted = true;
        let send = async {
            self.to.write_u32(text.len() as u32).await?;
            self.to.write_all(&text).await?;
            Ok(self.to.flush().await?)
        };
        let sent = timeout(PATIENCE, send).await.context("the other node has stopped listening");
        if let Err(error) = sent.flatten() {
            return Err(self.why_it_stopped_listening(error).await);
        }
        self.is_interrupted = false;
        Ok(())
    }

    /// Waits for something that the other side should say at once.
    pub async fn hear_soon(&mut self) -> Result<Message> {
        self.hear_within(PATIENCE).await
    }

    async fn hear_within(&mut self, time: Duration) -> Result<Message> {
        timeout(time, self.hear()).await.context("the other node has stopped answering")?
    }

    /// Waits for the other side to speak, for as long as it takes.
    pub async fn hear(&mut self) -> Result<Message> {
        let length = self.from.read_u32().await.context("the other node is gone")? as usize;
        ensure!(length <= LONGEST_MESSAGE, "the other node sent a message that is too long");
        let mut text = vec![0; length];
        self.from.read_exact(&mut text).await.context("the other node is gone")?;
        serde_json::from_slice(&text).map_err(|error| {
            // This may quote all that the other node has written.
            let error = printable(&error.to_string());
            anyhow!("the other node speaks another version of Mulo: {error}")
        })
    }

    /// Returns when the other side leaves, and fails when it is out of reach. To be used
    /// only while it has nothing to say: anything it says counts as leaving.
    pub async fn other_side_left(&mut self) -> Result<()> {
        match self.from.read(&mut [0]).await.map_err(anyhow::Error::from) {
            Err(error) if net::is_out_of_reach(&error) => Err(error),
            _ => Ok(()),
        }
    }

    /// Asks for the files that this node does not have yet.
    pub async fn fetch_missing(&mut self, files: &[UnitFile], store: &Arc<Store>) -> Result<()> {
        let missing = store.find_missing(files).await?;
        let hashes = missing.iter().map(|file| file.hash).collect();
        self.say(&Message::SendFiles(hashes)).await?;
        let size = total_size(&missing);
        let receive = async {
            let mut transfer = self.traffic.receiving.start(size);
            let count = |bytes: &[u8]| transfer.count(bytes.len());
            let mut from = InspectReader::new(&mut self.from, count);
            for file in missing {
                store.receive(&mut from, file.hash, file.size).await?;
            }
            Ok(())
        };
        let time = time_to_send(size);
        timeout(time, receive).await.context("the other node sends its files too slowly")?
    }

    /// Sends the files that the other side is missing, but only if they belong
    /// to the unit we are talking about.
    pub async fn hand_over(&mut self, files: &[UnitFile], store: &Store) -> Result<()> {
        // The other side may first have to read those that it has from before.
        let time = time_to_send(total_size(files));
        let missing = match self.hear_within(time).await? {
            Message::SendFiles(missing) => missing,
            other => return Err(instead_of_an_answer(other)),
        };
        let offered: HashMap<FileHash, &UnitFile> =
            files.iter().map(|file| (file.hash, file)).collect();
        let missing: Option<Vec<&UnitFile>> =
            missing.iter().map(|hash| offered.get(hash).copied()).collect();
        let missing = missing.context("the other node asked for a file of something else")?;
        let send = async {
            let mut transfer = self.traffic.sending.start(total_size(missing.iter().copied()));
            for file in missing {
                let file = File::open(store.path(file.hash)).await?;
                let count = |bytes: &[u8]| transfer.count(bytes.len());
                io::copy(&mut InspectReader::new(file, count), &mut self.to).await?;
            }
            Ok(self.to.flush().await?)
        };
        let sent =
            timeout(time, send).await.context("the other node receives its files too slowly");
        if let Err(error) = sent.flatten() {
            return Err(self.why_it_stopped_listening(error).await);
        }
        Ok(())
    }

    /// Asks for this many bytes, and throws them away. Returns how long the others
    /// took to arrive after the first.
    pub async fn fetch_nothing(&mut self, size: u64) -> Result<Duration> {
        self.say(&Message::SendBytes(size)).await?;
        self.from.read_u8().await.context("the other node is gone")?;
        let (start, others) = (Instant::now(), size - 1);
        let received = io::copy(&mut (&mut self.from).take(others), &mut io::sink()).await?;
        ensure!(received == others, "the other node is gone");
        Ok(start.elapsed())
    }

    /// Sends this many bytes that mean nothing. They are encrypted like all others,
    /// so nothing along the way can take advantage of it.
    pub async fn send_nothing(&mut self, size: u64) -> Result<()> {
        self.is_interrupted = true;
        io::copy(&mut io::repeat(0).take(size), &mut self.to).await?;
        self.to.flush().await?;
        self.is_interrupted = false;
        Ok(())
    }

    /// Whoever leaves while we speak has often said why. Otherwise, all that we
    /// know is this error.
    async fn why_it_stopped_listening(&mut self, error: anyhow::Error) -> anyhow::Error {
        match timeout(TIME_TO_SAY_WHY, self.hear()).await {
            Ok(Ok(message)) => instead_of_an_answer(message),
            _ => error,
        }
    }
}

/// What it means to hear this message while waiting for another one.
pub fn instead_of_an_answer(message: Message) -> anyhow::Error {
    match message {
        Message::Refuse { reason } => anyhow!(printable(&reason)),
        Message::TakenBack => anyhow!(TakenBack),
        Message::NoRoom => anyhow!(NoRoom),
        _ => anyhow!("it said something out of place"),
    }
}

impl fmt::Display for TakenBack {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "its owner has taken it back")
    }
}

impl fmt::Display for NoRoom {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "it has no room for the files of one more unit")
    }
}

/// How long files with this total size may take to travel.
fn time_to_send(size: u64) -> Duration {
    PATIENCE + Duration::from_secs(size / SLOWEST_TRANSFER)
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    use super::*;
    use crate::quantity::Size;
    use crate::receipt::Receipt;
    use crate::round::tests::someone;

    fn store() -> (tempfile::TempDir, Arc<Store>) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().into(), Size::gigabytes(1)).unwrap();
        (folder, Arc::new(store))
    }

    fn file(store: &Store, content: &[u8]) -> UnitFile {
        let (hash, size) = store.add(content).unwrap();
        UnitFile { path: "in/file".into(), hash, size }
    }

    /// Other nodes say exactly this. If a message has to change, raise the
    /// number in `PROTOCOL`, so that nodes which would not understand each
    /// other do not even connect.
    #[test]
    fn messages_stay_as_they_are_for_as_long_as_the_protocol_does() {
        let hash = "0".repeat(64);
        let file = json!({"path": "job/train.py", "hash": hash, "size": 1200});
        let needs = json!({
            "image": "torch",
            "libraries": {"names": ["timm"], "python": "cpython-313-x86_64-linux-gnu"},
            "files": "1MB",
            "limits": {
                "gpu": "preferred", "cpus": 2, "memory": "4GB", "timeout": "15m", "results": "1GB"
            },
        });
        let mut for_a_large_gpu = needs.clone();
        for_a_large_gpu["limits"]["gpu_memory"] = json!("12GB");
        let unit = json!({
            "job": "unet-train-5d1c9a02", "unit": 0, "units": 4, "round": 3, "seed": 7,
            "needs": needs, "run": ["python", "/job/train.py"], "files": [file],
        });
        // How a whole training goes on without its requester.
        let mut round_of_a_training = unit.clone();
        round_of_a_training["errand"] = json!({
            "rounds": 40, "state": "state.safetensors", "search": {
                "goal": "lowest loss", "patience": 10, "since": 0,
                "best": {"round": 2, "goal": "lowest loss", "value": 0.0595},
            },
        });
        let mut round_of_another = unit.clone();
        round_of_another["errand"] = json!({"rounds": 40, "state": "state.safetensors"});
        let machine = json!({"device": "cuda", "kind": "a fast one", "speed": 950.5});
        let describe = |now: Value| {
            json!({"Description": {
                "processor": "a fast one", "gpu": "a faster one", "cpus": 12, "memory": "32GB",
                "lent_cpus": 8, "lent_memory": "16GB", "lends_gpu": true, "now": now,
            }})
        };
        let messages = [
            json!({"AskForTurn": needs}),
            json!({"AskForTurn": for_a_large_gpu}),
            json!({"Refuse": {"reason": "it lends no GPU"}}),
            json!({"YourTurn": machine}),
            json!({"Run": unit}),
            json!({"Run": round_of_a_training}),
            json!({"Run": round_of_another}),
            json!({"SendFiles": [hash]}),
            json!("Started"),
            json!({"Screen": {"lost": 0, "lines": ["loss 0.5"], "unfinished": [" 20%|##  |"]}}),
            json!({"Ended": {"Finished": {"results": [file], "seconds": 31.5, "memory": "1GB"}}}),
            // Nobody may have been able to measure the memory.
            json!({"Ended": {"Finished": {"results": [file], "seconds": 31.5}}}),
            json!({"Ended": {"Finished": {"results": [file], "seconds": 31.5, "gpu_memory": "6GB"}}}),
            json!({"Ended": {"Failed": {"reason": "it used too much memory"}}}),
            json!("TakenBack"),
            json!("NoRoom"),
            json!({"Accept": {"credits": 6012.5}}),
            json!({"ShowReceipts": {"after": 53}}),
            json!({"Receipts": [{"text": "{}", "signature": vec![0; 64]}]}),
            json!("DescribeMachine"),
            describe(json!({
                "processor": 12, "free_memory": "20GB", "gpu": 97, "free_gpu_memory": "4GB",
                "temperature": 71, "units": {"running": 1, "waiting": 2},
            })),
            // An owner can hide all this.
            describe(json!({})),
            json!("TestLine"),
            json!("Ready"),
            json!({"SendBytes": 65536}),
            json!({"Measured": {"speed": 98000000}}),
            json!({"AskForOffer": needs}),
            json!({"Offer": {"machine": machine, "share": 0.25, "cpus": 8, "memory": "16GB"}}),
            json!("ShowErrands"),
            json!({"Errands": ["unet-train-5d1c9a02"]}),
            json!({"KeepErrands": ["unet-train-5d1c9a02"]}),
            json!({"LeaveErrand": round_of_a_training}),
            json!("ErrandKept"),
            json!({"Collect": {"job": "unet-train-5d1c9a02", "from": 3}}),
            json!({"StillRunning": {"round": 5, "machine": machine}}),
            json!({"Rounds": {"done": [
                {"round": 3, "machine": machine, "results": [file], "seconds": 31.5,
                 "memory": "1GB", "printed": file},
                {"round": 4, "machine": machine, "results": [], "seconds": 30.0, "printed": file},
            ]}}),
            json!({"Rounds": {"done": [], "problem": "round 5 went wrong: it has crashed"}}),
        ];
        messages.into_iter().for_each(is_still_written_as::<Message>);
        // This is the text inside the last message.
        is_still_written_as::<Receipt>(json!({
            "number": 54, "previous": hash, "requester": someone(1), "worker": someone(2),
            "credits": 6012.5, "is_total": false, "date": "2026-12-26",
        }));
    }

    fn is_still_written_as<T: Serialize + DeserializeOwned>(text: Value) {
        let understood: T = serde_json::from_value(text.clone()).unwrap();
        assert_eq!(serde_json::to_value(understood).unwrap(), text);
    }

    #[tokio::test]
    async fn only_the_missing_files_are_sent() {
        let ((_a, sender), (_b, receiver)) = (store(), store());
        let files = [file(&sender, b"known"), file(&sender, b"new"), file(&sender, b"new")];
        file(&receiver, b"known");

        let (mut one, mut other) = Conversation::within_this_node();
        let (fetched, handed_over) =
            tokio::join!(one.fetch_missing(&files, &receiver), other.hand_over(&files, &sender));
        fetched.unwrap();
        handed_over.unwrap();
        assert_eq!(receiver.read(files[1].hash).unwrap(), b"new");
    }

    #[tokio::test]
    async fn a_node_cannot_ask_for_files_of_something_else() {
        let ((_a, sender), (_b, receiver)) = (store(), store());
        let (offered, secret) = (file(&sender, b"offered"), file(&sender, b"secret"));

        let (mut one, mut other) = Conversation::within_this_node();
        let request = async {
            let _ = one.fetch_missing(&[secret], &receiver).await;
            drop(one);
        };
        let (_, handed_over) = tokio::join!(request, async {
            let result = other.hand_over(&[offered], &sender).await;
            drop(other);
            result
        });
        assert!(handed_over.is_err());
    }

    #[tokio::test]
    async fn whoever_leaves_while_we_speak_has_said_why() {
        let (_folder, sender) = store();
        // It is too large to be sent before the other side leaves.
        let files = [file(&sender, &[7; 1 << 20])];
        let goodbyes = [
            (Message::TakenBack, "its owner has taken it back"),
            (Message::Refuse { reason: "no room".into() }, "no room"),
        ];
        for (goodbye, expected) in goodbyes {
            let (mut one, mut other) = Conversation::within_this_node();
            one.say(&Message::SendFiles(vec![files[0].hash])).await.unwrap();
            one.say(&goodbye).await.unwrap();
            drop(one);
            let error = other.hand_over(&files, &sender).await.unwrap_err();
            assert_eq!(error.to_string(), expected);

            let (mut one, mut other) = Conversation::within_this_node();
            one.say(&goodbye).await.unwrap();
            drop(one);
            let error = other.say(&Message::Started).await.unwrap_err();
            assert_eq!(error.to_string(), expected);
        }
    }

    #[tokio::test]
    async fn nothing_is_said_after_a_message_that_was_left_halfway() {
        let (mut one, mut other) = Conversation::within_this_node();
        let long = Message::Refuse { reason: "blah ".repeat(100_000) };
        let attempt = timeout(Duration::from_millis(10), one.say(&long)).await;
        assert!(attempt.is_err(), "nobody was listening");
        tokio::select! {
            said = one.say(&Message::TakenBack) => assert!(said.is_err()),
            _ = other.hear() => unreachable!("the rest of the long message never comes"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_node_that_stops_listening_is_given_up() {
        let (mut one, _other) = Conversation::within_this_node();
        let speak = async {
            loop {
                one.say(&Message::Refuse { reason: "blah ".repeat(100) }).await?;
            }
        };
        let error: anyhow::Error = Result::<()>::unwrap_err(speak.await);
        assert_eq!(error.to_string(), "the other node has stopped listening");
    }

    #[tokio::test(start_paused = true)]
    async fn files_may_take_long_to_arrive_but_not_forever() {
        let ((_a, sender), (_b, receiver)) = (store(), store());
        let content = vec![7; 100 << 20];
        let files = [file(&sender, &content)];

        for (pause, is_accepted) in [(10, false), (1, true)] {
            let (mut one, mut other) = Conversation::within_this_node();
            let send_slowly = async {
                other.hear().await.unwrap();
                for part in content.chunks(1 << 20) {
                    tokio::time::sleep(Duration::from_secs(pause)).await;
                    other.to.write_all(part).await.unwrap();
                }
                std::future::pending().await
            };
            let fetched = tokio::select! {
                result = one.fetch_missing(&files, &receiver) => result,
                () = send_slowly => unreachable!(),
            };
            assert_eq!(fetched.is_ok(), is_accepted, "{fetched:?}");
        }
    }

    /// Someone with a slow disk may have kept most of a large job from before.
    #[tokio::test(start_paused = true)]
    async fn whoever_has_much_to_read_may_answer_later() {
        let (_folder, sender) = store();
        let files = [UnitFile { size: 100 << 20, ..file(&sender, b"large") }];
        for (seconds, is_accepted) in [(200, true), (300, false)] {
            let (mut one, mut other) = Conversation::within_this_node();
            let read = async {
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                one.say(&Message::SendFiles(Vec::new())).await.unwrap();
            };
            let (sent, ()) = tokio::join!(other.hand_over(&files, &sender), read);
            assert_eq!(sent.is_ok(), is_accepted, "after {seconds} seconds: {sent:?}");
        }
    }

    #[tokio::test]
    async fn leaving_a_conversation_is_noticed() {
        let (one, mut other) = Conversation::within_this_node();
        drop(one);
        other.other_side_left().await.unwrap();
        assert!(other.hear().await.is_err());
    }
}
