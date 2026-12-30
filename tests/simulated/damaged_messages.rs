//! Machines that we trust, but whose messages make no sense. Their program may
//! be of another version, or have a mistake, or be made to do harm.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use iroh::SecretKey;
use mulo::commands::Request;
use mulo::job::{UnitFile, WorkUnit};
use mulo::ledger::Ledger;
use mulo::merit;
use mulo::net::protocol::{Conversation, Message};
use mulo::net::{self, NodeId};
use mulo::quantity::Size;
use mulo::receipt::Chain;
use mulo::requester::{self, Answer, Delivery, Failure, News};
use mulo::results;
use mulo::runner::Outcome;
use mulo::screen::Update;
use mulo::statistics;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::{sleep, timeout};

use crate::damage::Damage;
use crate::names::{connect_to, say as introduce_as};
use crate::simulation::{Machine, SimulatedNode, unit_with, wait_until, your_turn};

/// So many damaged conversations, introductions and receipts.
const CASES: u64 = 2000;

/// What one side of a conversation does.
#[derive(Clone)]
enum Step {
    Say(Value),
    /// Waits for a message.
    Listen,
    /// Sends the content of some files.
    Send(Vec<u8>),
    /// Waits for files with this size in all.
    Receive(usize),
}

fn say(message: Message) -> Step {
    Step::Say(serde_json::to_value(message).unwrap())
}

/// A message as it travels.
fn encode(message: &Value) -> Vec<u8> {
    let text = message.to_string().into_bytes();
    [&(text.len() as u32).to_be_bytes()[..], &text].concat()
}

/// Changes what one side is going to say or to send, or in which order.
fn spoil(damage: &mut Damage, script: &mut Vec<Step>) {
    for _ in 0..1 + damage.one_of(2) {
        let place = damage.one_of(script.len());
        match damage.one_of(8) {
            0 if script.len() > 1 => drop(script.remove(place)),
            1 => script.insert(place, script[damage.one_of(script.len())].clone()),
            2 => script.truncate(place + 1),
            _ => spoil_step(damage, &mut script[place]),
        }
    }
}

fn spoil_step(damage: &mut Damage, step: &mut Step) {
    match step {
        Step::Say(message) if damage.happens(0.2) => {
            let mut bytes = encode(message);
            damage.spoil_bytes(&mut bytes);
            *step = Step::Send(bytes);
        }
        Step::Say(message) => damage.spoil_json(message),
        Step::Send(content) => damage.spoil_bytes(content),
        Step::Receive(size) => *size = damage.one_of(2 * *size),
        Step::Listen => {}
    }
}

/// Plays one side of a conversation. After its last step it may leave at once, or
/// stay there without a word.
async fn play(script: Vec<Step>, mut stream: DuplexStream, silence: Duration) {
    for step in script {
        let step = async {
            match step {
                Step::Say(message) => stream.write_all(&encode(&message)).await,
                Step::Send(content) => stream.write_all(&content).await,
                Step::Listen => {
                    let length = stream.read_u32().await?;
                    stream.read_exact(&mut vec![0; length as usize]).await.map(drop)
                }
                Step::Receive(size) => stream.read_exact(&mut vec![0; size]).await.map(drop),
            }
        };
        if let Ok(Err(_)) = timeout(Duration::from_secs(300), step).await {
            return; // The other side has left.
        }
    }
    sleep(silence).await;
}

/// Our side of a conversation, and the stream where the other one is played.
fn conversation() -> (Conversation, DuplexStream) {
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (from, to) = tokio::io::split(ours);
    (Conversation::new(from, to, Arc::default()), theirs)
}

fn silence_after(damage: &mut Damage) -> Duration {
    Duration::from_secs(if damage.happens(0.5) { 0 } else { 600 })
}

/// What went wrong is shown to people, so it must not repeat all that a node hears.
fn assert_can_be_shown(error: &str, case: u64) {
    let is_fine = |line: &str| line.len() < 2000 && !line.contains(char::is_control);
    assert!(error.lines().all(is_fine), "case {case}: {error:?}");
}

fn keep(node: &SimulatedNode, path: &str, content: &str) -> UnitFile {
    let (hash, size) = node.node.store.add(content.as_bytes()).unwrap();
    UnitFile { path: path.into(), hash, size }
}

/// The requester's side of a conversation about a unit with this input.
fn ask_for_a_unit(elsewhere: &SimulatedNode, input: &str) -> Vec<Step> {
    let file = keep(elsewhere, "in/data/a.txt", input);
    let unit = WorkUnit { run: vec!["infer".into(), "10".into()], ..unit_with(&[file]) };
    vec![
        say(Message::AskForTurn(unit.needs.clone())),
        Step::Listen,
        say(Message::Run(Box::new(unit))),
        Step::Listen,
        Step::Send(input.into()),
        // It has started, it prints a line, and it has ended.
        Step::Listen,
        Step::Listen,
        Step::Listen,
        say(Message::SendFiles(Vec::new())),
        say(Message::Accept { credits: 1.0 }),
    ]
}

#[tokio::test(start_paused = true)]
async fn a_worker_is_ready_for_the_next_unit_whatever_a_requester_says() {
    let pc = Machine::named("pc").start_alone().await;
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    let friend: NodeId = SecretKey::generate().public();
    let serve = async |script, silence| {
        let (ours, theirs) = conversation();
        let answer = net::answer(&pc.node, friend, ours);
        tokio::join!(answer, play(script, theirs, silence)).0
    };
    let work_done = || pc.node.ledger.history(friend).unwrap().given;
    for case in 0..CASES {
        let mut damage = Damage::new(case);
        let mut script = ask_for_a_unit(&elsewhere, &format!("the input of case {case}"));
        spoil(&mut damage, &mut script);
        if let Err(error) = serve(script, silence_after(&mut damage)).await {
            assert_can_be_shown(&format!("{error:#}"), case);
        }
        assert!(!pc.node.queue.is_used_by_others(), "case {case}");
    }
    let before = work_done();
    serve(ask_for_a_unit(&elsewhere, "a good one"), Duration::ZERO).await.unwrap();
    assert!(work_done() > before);

    // If something were still reserved, there would be no room for a file like this.
    let hash = "0".repeat(64).parse().unwrap();
    let largest = UnitFile { path: "in/all".into(), hash, size: Size::gigabytes(1).0 };
    assert!(pc.node.store.reserve(&[largest]).is_ok());
}

/// The worker's side of a conversation about a unit with this input.
fn do_a_unit(elsewhere: &SimulatedNode, input: &UnitFile, case: u64) -> Vec<Step> {
    let contents = [format!("{{\"loss\": {case}}}"), "[1, 2]".into()];
    let metrics = keep(elsewhere, "metrics.json", &contents[0]);
    let results = vec![metrics, keep(elsewhere, "deep/answers.json", &contents[1])];
    let update = Update { lost: 3, lines: vec!["one".into()], unfinished: vec!["5%".into()] };
    vec![
        Step::Listen,
        say(your_turn(100.0)),
        Step::Listen,
        say(Message::SendFiles(vec![input.hash])),
        Step::Receive(input.size as usize),
        say(Message::Started),
        say(Message::Output("a line".into())),
        say(Message::Screen(update)),
        say(Message::Ended(Outcome::Finished { results, seconds: 1.0, memory: Some(Size(7)) })),
        Step::Listen,
        Step::Send(contents.concat().into_bytes()),
    ]
}

#[tokio::test(start_paused = true)]
async fn a_requester_accepts_only_what_makes_sense_whatever_a_worker_says() {
    let laptop = Machine::named("laptop").start_alone().await;
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    let (worker, store) = (SecretKey::generate().public(), &laptop.node.store);
    let input = keep(&laptop, "in/data/a.txt", "the input");
    let unit = unit_with(std::slice::from_ref(&input));
    // Whatever it prints ends up on the terminal of our owner.
    let show = |news| {
        if let News::Printed(update) = news {
            let lines = update.lines.iter().chain(&update.unfinished);
            lines.for_each(|line| assert_can_be_shown(&line.replace("\x1b[", ""), CASES));
        }
    };
    let run = async |script, silence| -> Result<Delivery, Failure> {
        let (ours, theirs) = conversation();
        let run = async {
            match requester::ask_for_turn(worker, ours, &unit.needs).await? {
                Answer::Yes(mut turn) => turn.run(&unit, store, show).await,
                Answer::No(reason) => Err(Failure::Unit(reason)),
            }
        };
        tokio::join!(run, play(script, theirs, silence)).0
    };
    run(do_a_unit(&elsewhere, &input, CASES), Duration::ZERO).await.unwrap();
    for case in 0..CASES {
        let mut damage = Damage::new(case);
        let mut script = do_a_unit(&elsewhere, &input, case);
        spoil(&mut damage, &mut script);
        match run(script, silence_after(&mut damage)).await {
            Ok(Delivery { results, work, .. }) => {
                results::check(&results, unit.needs.limits.results).unwrap();
                assert!(results.iter().all(|file| store.has(file)), "case {case}");
                assert!(work.is_finite() && work >= 0.0, "case {case}: {work}");
            }
            Err(Failure::Unit(reason)) => assert_can_be_shown(&reason, case),
            Err(Failure::Worker(error)) => assert_can_be_shown(&format!("{error:#}"), case),
            Err(Failure::TakenBack | Failure::NoRoom) => {}
        }
    }
}

#[tokio::test]
async fn introductions_that_make_no_sense_change_nothing_else() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    for case in 0..CASES {
        let mut damage = Damage::new(case);
        let mut introduction = json!({"name": "tablet", "lent_for": "10m"});
        damage.spoil_json(&mut introduction);
        let mut text = introduction.to_string().into_bytes();
        if damage.happens(0.5) {
            damage.spoil_bytes(&mut text);
        }
        introduce_as(&connection, &text).await;
    }
    introduce_as(&connection, br#"{"name": "office pc", "lent_for": null}"#).await;
    wait_until("the last name", || laptop.node.name_of(us.id()) == "office pc").await;
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    let machines = shown.lines().filter(|line| !line.starts_with(' '));
    assert!(shown.contains("trusted, connected") && machines.count() == 2, "{shown}");
}

#[tokio::test]
async fn a_damaged_description_can_always_be_shown() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    introduce_as(&connection, br#"{"name": "pc", "lent_for": null, "revision": 1}"#).await;
    assert!(laptop.node.network.knows_our_questions(us.id()).await);
    let _about_receipts = connection.accept_bi().await.unwrap();
    let description = json!({"Description": {
        "processor": "a fast one", "gpu": "a faster one", "cpus": 12, "memory": "32GB",
        "lent_cpus": 8, "lent_memory": "16GB", "lends_gpu": true,
        "now": {"processor": 12, "free_memory": "20GB", "units": {"running": 1, "waiting": 2}},
    }});
    for case in 0..CASES {
        let mut message = description.clone();
        Damage::new(case).spoil_json(&mut message);
        let answer = async {
            let (mut to, _from) = connection.accept_bi().await.unwrap();
            to.write_all(&encode(&message)).await.unwrap();
        };
        let (lines, ()) = tokio::join!(statistics::ask(&laptop.node, us.id()), answer);
        assert!((1..=2).contains(&lines.len()), "case {case}: {lines:?}");
        lines.iter().for_each(|line| assert_can_be_shown(line, case));
    }
}

#[test]
fn damaged_receipts_never_change_a_credit() {
    let (friend, us) = (SecretKey::generate(), SecretKey::generate());
    let mut chain = Chain::default();
    let mut sign = |credits| chain.sign_next(&friend, us.public(), credits).unwrap();
    let receipts = Message::Receipts(vec![sign(100.0), sign(200.0), sign(-50.0)]);
    let good = serde_json::to_value(receipts).unwrap();
    let ledger = Ledger::open(Path::new(":memory:"), us).unwrap();
    for case in 0..CASES {
        let mut message = good.clone();
        Damage::new(case).spoil_json(&mut message);
        let Ok(Message::Receipts(receipts)) = serde_json::from_value(message) else { continue };
        let read = ledger.read_receipts(friend.public(), &receipts);
        let credits = ledger.signed_for_by(friend.public()).unwrap();
        // The last ones may be missing, and then they arrive another time.
        let possible = if read.is_ok() { &[0.0, 100.0, 300.0, 250.0][..] } else { &[0.0] };
        assert!(possible.contains(&credits), "case {case}: {credits}");
        ledger.distrust(friend.public()).unwrap();
    }
}

#[test]
fn absurd_credits_leave_a_part_of_the_machine_to_everyone() {
    let friends = [(); 3].map(|()| SecretKey::generate());
    let ids = friends.each_ref().map(SecretKey::public);
    for case in 0..CASES / 10 {
        let mut damage = Damage::new(case);
        let ledger = Ledger::open(Path::new(":memory:"), SecretKey::generate()).unwrap();
        for (friend, id) in friends.iter().zip(ids) {
            ledger.trust(id, "friend", None).unwrap();
            ledger.record_received(id, 100.0).unwrap();
            let mut chain = Chain::default();
            let mut sign = |_| {
                let credits = damage.absurd_number().as_f64().unwrap();
                chain.sign_next(friend, ids[damage.one_of(3)], credits).unwrap()
            };
            let receipts: Vec<_> = (0..5).map(&mut sign).collect();
            // If they do not add up, they are not believed.
            let _ = ledger.read_receipts(id, &receipts);
        }
        let deserved = ledger.debts().unwrap().split_among(&ids.into());
        let shares: Vec<f64> = merit::shares(&deserved).into_values().collect();
        assert!(shares.iter().all(|share| *share > 0.01), "case {case}: {shares:?}");
        assert!((shares.iter().sum::<f64>() - 1.0).abs() < 1e-6, "case {case}: {shares:?}");
    }
}
