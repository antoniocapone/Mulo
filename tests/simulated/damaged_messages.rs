//! Machines that we trust, but whose messages make no sense. Their program may
//! be of another version, or have a mistake, or be made to do harm.

use std::fs::File;
use std::path::Path;
use std::slice;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::Utc;
use iroh::SecretKey;
use mulo::collecting::Collector;
use mulo::commands::Request;
use mulo::errands::RoundDone;
use mulo::job::{UnitFile, WorkUnit};
use mulo::keepers::Keeper;
use mulo::ledger::Ledger;
use mulo::machine::Device;
use mulo::merit;
use mulo::net::protocol::{Conversation, Message};
use mulo::net::{self, NodeId};
use mulo::quantity::{Alone, Size};
use mulo::receipt::Chain;
use mulo::requester::{self, Answer, Delivery, Failure, News};
use mulo::results;
use mulo::runner::fake::STATE;
use mulo::runner::{MachineInfo, Outcome, Took};
use mulo::saving::ResultsFolder;
use mulo::screen::Update;
use mulo::settings::Changes;
use mulo::statistics;
use mulo::store::FileHash;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::{sleep, timeout};

use crate::damage::Damage;
use crate::names::{connect_to, say as introduce_as};
use crate::simulation::{Job, Machine, SimulatedNode, unit_with, wait_until, your_turn};

/// So many damaged conversations, introductions and receipts.
const CASES: u64 = 2000;
/// The length of the trainings that go on without their requester.
const ROUNDS: u32 = 4;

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
    ask_for(WorkUnit { run: vec!["infer".into(), "10".into()], ..unit_with(&[file]) }, input)
}

/// The same about a round of a training that goes on when its requester is away.
fn ask_for_a_training(elsewhere: &SimulatedNode, input: &str, name: &str) -> Vec<Step> {
    ask_for(first_round_of(elsewhere, input, name), input)
}

/// The same for one that has to wait for its turn.
fn leave_a_training(elsewhere: &SimulatedNode, input: &str, name: &str) -> Vec<Step> {
    leave(first_round_of(elsewhere, input, name), input)
}

fn leave(unit: WorkUnit, input: &str) -> Vec<Step> {
    let leave = say(Message::LeaveErrand(Box::new(unit)));
    vec![leave, Step::Listen, Step::Send(input.into()), Step::Listen]
}

fn first_round_of(elsewhere: &SimulatedNode, input: &str, name: &str) -> WorkUnit {
    let file = keep(elsewhere, "in/data/a.txt", input);
    let search = json!({"goal": "lowest loss", "patience": 10, "since": 0, "best": null});
    let errand = json!({"rounds": ROUNDS, "state": STATE, "search": search});
    WorkUnit {
        job: name.into(),
        units: 1,
        run: vec!["measure".into(), "10".into()],
        errand: serde_json::from_value(errand).unwrap(),
        ..unit_with(&[file])
    }
}

fn ask_for(unit: WorkUnit, input: &str) -> Vec<Step> {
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
        let is_free = || !pc.node.queue.is_used_by_others();
        wait_until(&format!("the end of case {case}"), is_free).await;
    }
    let before = work_done();
    serve(ask_for_a_unit(&elsewhere, "a good one"), Duration::ZERO).await.unwrap();
    assert!(work_done() > before);

    // If something were still reserved, there would be no room for a file like this.
    let hash = "0".repeat(64).parse().unwrap();
    let largest = UnitFile { path: "in/all".into(), hash, size: Size::gigabytes(1).0 };
    assert!(pc.node.store.reserve(&[largest]).is_ok());
}

/// The requester's side of a conversation about all that was done without it.
fn collect(name: &str, from: u32) -> Vec<Step> {
    let mut script =
        vec![say(Message::Collect { job: name.into(), from, files: None }), Step::Listen];
    // For each round its results, and then what it has printed.
    script.extend((0..2 * (ROUNDS - from)).map(|_| say(Message::SendFiles(Vec::new()))));
    script.push(say(Message::Accept { credits: 1.0 }));
    script
}

/// It must neither get stuck nor keep anything for ever, whatever its friend wants.
#[tokio::test(start_paused = true)]
async fn a_machine_that_goes_on_alone_survives_whatever_its_requester_says() {
    let pc = Machine::named("pc").start_alone().await;
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    // It is not connected, so its trainings go on alone at once.
    let friend: NodeId = SecretKey::generate().public();
    let serve = async |script| {
        let (ours, theirs) = conversation();
        let answer = net::answer(&pc.node, friend, ours);
        tokio::join!(answer, play(script, theirs, Duration::ZERO)).0
    };
    let find = |name: &str| pc.node.errands.find(friend, name);
    let mut were_done = 0;
    // Each of them leaves many files in the store, which gets slower.
    let cases = CASES / 4;
    for case in 0..cases {
        let (mut damage, name) = (Damage::new(case), format!("training-{case}"));
        let order = if case % 2 == 0 { ask_for_a_training } else { leave_a_training };
        let mut order = order(&elsewhere, &format!("the input of case {case}"), &name);
        let mut question = collect(&name, 1);
        // Either what it has to do makes no sense, or the question how far it has got.
        let spoiled = if damage.happens(0.5) { &mut order } else { &mut question };
        spoil(&mut damage, spoiled);
        for script in [order, question] {
            if let Err(error) = serve(script).await {
                assert_can_be_shown(&format!("{error:#}"), case);
            }
            // Time for some rounds. It could be asked for four billions.
            sleep(Duration::from_millis(50)).await;
        }
        were_done += u32::from(find(&name).is_some_and(|errand| errand.rounds_done() == ROUNDS));
        // Nobody trusts anybody any more, so all of them go away.
        pc.node.errands.keep_only_those_of(&[]).await;
        let is_free = || !pc.node.queue.is_used_by_others();
        wait_until(&format!("the end of case {case}"), is_free).await;
    }
    assert!(were_done > cases as u32 / 2, "only {were_done} got to the end");

    serve(ask_for_a_training(&elsewhere, "a good one", "good")).await.unwrap();
    let is_done = || find("good").is_some_and(|errand| errand.rounds_done() == ROUNDS);
    wait_until("the good one", is_done).await;
    serve(collect("good", 1)).await.unwrap();
    pc.node.errands.keep_only_those_of(&[]).await;
    let hash = "0".repeat(64).parse().unwrap();
    let largest = UnitFile { path: "in/all".into(), hash, size: Size::gigabytes(1).0 };
    let has_room = || pc.node.store.reserve(slice::from_ref(&largest)).is_ok();
    wait_until("all files to be of no use", has_room).await;
}

/// Each of them takes a little memory, and may fill the disk.
#[tokio::test(start_paused = true)]
async fn a_friend_cannot_leave_more_trainings_than_a_machine_can_keep() {
    let pc = Machine::named("pc").start_alone().await;
    let friend: NodeId = SecretKey::generate().public();
    for number in 0..60 {
        let (ours, theirs) = conversation();
        let script = ask_for_a_training(&pc, "the input", &format!("training-{number}"));
        // The file is there already, so there is nothing to send.
        let script = script.into_iter().filter(|step| !matches!(step, Step::Send(_))).collect();
        let answer = net::answer(&pc.node, friend, ours);
        tokio::join!(answer, play(script, theirs, Duration::ZERO)).0.unwrap();
    }
    assert_eq!(pc.node.errands.names_of(friend).len(), 50);
}

/// Its version of Mulo may be another one, and not listen to what our owner wants.
#[tokio::test(start_paused = true)]
async fn a_friend_cannot_leave_a_training_where_the_owner_does_not_want_it() {
    let pc = Machine::named("pc").start_alone().await;
    let changes = Changes { alone: Some(Alone::Never), ..Changes::default() };
    pc.command(Request::Share(changes)).await.unwrap();
    let friend: NodeId = SecretKey::generate().public();
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    for ask in [leave_a_training, ask_for_a_training] {
        let (ours, theirs) = conversation();
        let script = ask(&elsewhere, "the input", "unwanted");
        let answer = net::answer(&pc.node, friend, ours);
        tokio::join!(answer, play(script, theirs, Duration::ZERO)).0.unwrap();
        assert!(pc.node.errands.names_of(friend).is_empty());
    }
    assert_eq!(pc.units_begun(), 1, "it only does the round that it was asked for");
}

/// Those that nobody has used for longest make room for others.
#[tokio::test(start_paused = true)]
async fn the_files_of_a_training_that_waits_do_not_grow_old() {
    let pc = Machine::named("pc").start_alone().await;
    let friend: NodeId = SecretKey::generate().public();
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    let mut long = first_round_of(&elsewhere, "another input", "running");
    long.run = vec!["train".into(), "3000000".into()];
    long.needs.limits.cpus = 4;
    let waiting = leave_a_training(&elsewhere, "the input", "waiting");
    for script in [leave(long, "another input"), waiting] {
        let (ours, theirs) = conversation();
        let answer = net::answer(&pc.node, friend, ours);
        tokio::join!(answer, play(script, theirs, Duration::ZERO)).0.unwrap();
        wait_until("the long one to run", || pc.units_begun() == 1).await;
    }
    let place = pc.node.store.path(FileHash::of(b"the input"));
    let days_ago = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
    File::open(&place).unwrap().set_modified(days_ago).unwrap();
    sleep(Duration::from_secs(10 * 60)).await;
    let age = place.metadata().unwrap().modified().unwrap().elapsed().unwrap();
    assert!(age < Duration::from_secs(3600), "{age:?}");
    assert_eq!(pc.units_begun(), 1, "its turn has come, so this shows nothing");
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
        say(Message::Screen(update)),
        say(Message::Ended(Outcome::Finished {
            results,
            took: Took { seconds: 1.0, memory: Some(Size(7)), gpu_memory: Some(Size(8)) },
        })),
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

/// The worker's side of a conversation about all that it has done alone. The first of its
/// rounds is still running when they meet again.
fn give_back(elsewhere: &SimulatedNode, case: u64) -> Vec<Step> {
    let machine = MachineInfo { device: Device::Cpu, kind: "pc".into(), speed: 100.0 };
    let show = |line: String| Update { lost: 0, lines: vec![line], unfinished: Vec::new() };
    let running = Message::StillRunning { round: 1, machine: machine.clone() };
    let mut script = vec![Step::Listen, say(running), say(Message::Screen(show("one".into())))];
    let (mut done, mut files) = (Vec::new(), Vec::new());
    for round in 1..ROUNDS {
        let metrics = format!("{{\"loss\": {round}.{case}}}");
        let state = format!("the state of round {round} in case {case}");
        let printed = serde_json::to_string(&show(format!("{round} of {case}"))).unwrap();
        let results =
            vec![keep(elsewhere, "metrics.json", &metrics), keep(elsewhere, STATE, &state)];
        files.extend([Step::Listen, Step::Send((metrics + &state).into())]);
        files.extend([Step::Listen, Step::Send(printed.clone().into())]);
        let printed = keep(elsewhere, "printed", &printed);
        let machine = machine.clone();
        done.push(RoundDone {
            round,
            machine,
            results,
            took: Took { seconds: 1.0, ..Took::default() },
            printed,
        });
    }
    script.push(say(Message::Rounds { done, problem: None }));
    script.extend(files);
    script.push(Step::Listen);
    script
}

#[tokio::test(start_paused = true)]
async fn only_rounds_that_make_sense_are_collected_whatever_a_worker_says() {
    let laptop = Machine::named("laptop").start_alone().await;
    let elsewhere = Machine::named("elsewhere").start_alone().await;
    let (node, worker) = (&laptop.node, SecretKey::generate().public());
    node.ledger.trust(worker, "pc", None).unwrap();
    // It waits for the pc, which is not there. So nobody else changes its folder.
    let work = format!("kind = \"rounds\"\nrounds = {ROUNDS}\nunits = 1\nstate = \"{STATE}\"");
    let (run, limits) = (r#"["measure", "10"]"#, "timeout = \"5m\"");
    let job = laptop.start_job_on(&["pc"], Job { run, work: &work, limits, verify: "" }).await;
    let results = ResultsFolder::open(&job, node.store.clone(), node.jobs.diary.clone()).unwrap();
    let keeper = Keeper {
        worker,
        name: "training".into(),
        since: Utc::now() - Duration::from_secs(3600),
        makes_inputs: false,
        is_ready: true,
        known_at: None,
        is_given_up: false,
    };
    let collect = async |script| {
        let (ours, theirs) = conversation();
        let mut halfway = None;
        let mut collector = Collector {
            node,
            job: &job,
            keeper: &keeper,
            results: &results,
            first_files: FileHash::of(b""),
            halfway: &mut halfway,
        };
        tokio::join!(collector.collect(1, ours), play(script, theirs, Duration::ZERO)).0
    };
    let good = collect(give_back(&elsewhere, CASES)).await.unwrap().unwrap();
    assert_eq!(good.rounds.len() as u32, ROUNDS - 1);
    let mut were_collected = 0;
    for case in 0..CASES / 4 {
        let mut damage = Damage::new(case);
        let mut script = give_back(&elsewhere, case);
        spoil(&mut damage, &mut script);
        match collect(script).await {
            Ok(Some(collected)) => {
                were_collected += 1;
                let numbers = collected.rounds.iter().map(|(round, _)| *round);
                assert!(numbers.eq((1..ROUNDS).take(collected.rounds.len())), "case {case}");
                for Delivery { results, work, took, .. } in
                    collected.rounds.iter().map(|(_, opinion)| &opinion.delivery)
                {
                    results::check(results, job.manifest.limits.results).unwrap();
                    assert!(work.is_finite() && *work >= 0.0, "case {case}: {work}");
                    assert!((0.0..=300.0).contains(&took.seconds), "case {case}: {took:?}");
                }
            }
            Ok(None) => {}
            Err(error) => assert_can_be_shown(&format!("{error:#}"), case),
        }
        let said = job.progress.report().lines.iter().cloned().collect::<Vec<_>>();
        said.iter().for_each(|line| assert_can_be_shown(line, case));
    }
    assert!(were_collected > 50, "only {were_collected} of them");
}

#[tokio::test]
async fn introductions_that_make_no_sense_change_nothing_else() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    for case in 0..CASES {
        let mut damage = Damage::new(case);
        let mut introduction = json!({"name": "tablet", "lent_for": "10m", "alone": "never"});
        damage.spoil_json(&mut introduction);
        let mut text = introduction.to_string().into_bytes();
        if damage.happens(0.5) {
            damage.spoil_bytes(&mut text);
        }
        introduce_as(&connection, &text).await;
    }
    introduce_as(&connection, br#"{"name": "office pc", "lent_for": null, "alone": "never"}"#)
        .await;
    wait_until("the last name", || laptop.node.name_of(us.id()) == "office pc").await;
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    let machines = shown.lines().filter(|line| !line.starts_with(' '));
    assert!(shown.contains("trusted, connected") && machines.count() == 2, "{shown}");
}

#[tokio::test]
async fn a_damaged_description_can_always_be_shown() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    introduce_as(&connection, br#"{"name": "pc", "lent_for": null, "alone": "never"}"#).await;
    wait_until("its name", || laptop.node.name_of(us.id()) == "pc").await;
    let _about_receipts = connection.accept_bi().await.unwrap();
    let _about_errands = connection.accept_bi().await.unwrap();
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
