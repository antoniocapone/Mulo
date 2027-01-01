//! How fast files travel between two machines, and what their owners see of it.

use std::cell::RefCell;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use mulo::commands::{Request, Submission};
use mulo::job::UnitFile;
use mulo::net;
use mulo::net::protocol::{Conversation, Message};
use mulo::quantity::Size;
use mulo::requester::{self, Answer, News};
use mulo::runner::{Outcome, Took};
use mulo::store::Store;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};
use tokio::time::{Instant, sleep, sleep_until};

use crate::names::{INTRODUCTION, connect_to, say};
use crate::notices::wait_to_be_asked;
use crate::page::Browser;
use crate::simulation::{
    Job, Machine, SimulatedNode, has_said, introduce, unit_with, wait_until, your_turn,
};

const JOB: Job =
    Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 1", limits: "", verify: "" };
pub const MEGABYTE: usize = 1 << 20;
/// How many bytes the slow line carries in a second.
const SLOW: usize = 2 * MEGABYTE;

/// Both sides of a conversation over a line that carries this many bytes in a
/// second, from us and to us.
pub fn over_a_line(sending: usize, receiving: usize) -> (Conversation, Conversation) {
    let [(our_end, one), (other, their_end)] = [(); 2].map(|()| tokio::io::duplex(MEGABYTE));
    let ((from_us, to_us), (from_them, to_them)) = (tokio::io::split(one), tokio::io::split(other));
    tokio::spawn(carry(from_us, to_them, sending));
    tokio::spawn(carry(from_them, to_us, receiving));
    let side = |end| {
        let (from, to) = tokio::io::split(end);
        Conversation::new(from, to, Arc::default())
    };
    (side(our_end), side(their_end))
}

async fn carry(mut from: ReadHalf<DuplexStream>, mut to: WriteHalf<DuplexStream>, speed: usize) {
    let mut buffer = vec![0; speed / 100];
    let mut end = Instant::now();
    while let Ok(count @ 1..) = from.read(&mut buffer).await {
        end = end.max(Instant::now()) + Duration::from_secs_f64(count as f64 / speed as f64);
        sleep_until(end).await;
        if to.write_all(&buffer[..count]).await.is_err() {
            break;
        }
    }
    // Whoever leaves on one side is seen to leave on the other.
    let _ = to.shutdown().await;
}

/// A file of this size in a store of its own.
fn file_of(megabytes: usize) -> (TempDir, Arc<Store>, UnitFile) {
    let folder = tempfile::tempdir().unwrap();
    let store = Store::open(folder.path().into(), Size::gigabytes(1)).unwrap();
    let (hash, size) = store.add(&*vec![7; megabytes * MEGABYTE]).unwrap();
    (folder, Arc::new(store), UnitFile { path: "data.json".into(), hash, size })
}

/// Sends a unit with these files to a `worker` at the other end of a slow line.
/// Returns what we are told, and after how many seconds.
async fn news_of_a_unit<Work: Future>(
    files: &[UnitFile],
    store: &Arc<Store>,
    worker: impl FnOnce(Conversation) -> Work,
) -> Vec<(u64, String)> {
    let (ours, theirs) = over_a_line(SLOW, SLOW);
    let (unit, news, start) = (unit_with(files), RefCell::new(Vec::new()), Instant::now());
    let tell = |told| {
        let text = match told {
            News::Started => "started".into(),
            News::Files(how_it_goes) => how_it_goes,
            News::Printed(update) => update.lines.join("\n"),
        };
        news.borrow_mut().push((start.elapsed().as_secs(), text));
    };
    let send = async {
        let id = iroh::SecretKey::generate().public();
        let turn = requester::ask_for_turn(id, ours, &unit.needs).await;
        let Ok(Answer::Yes(mut turn)) = turn else { panic!("it was refused a turn") };
        turn.run(&unit, store, tell).await.unwrap();
    };
    tokio::join!(worker(theirs), send);
    news.into_inner()
}

fn news(expected: &[(u64, &str)]) -> Vec<(u64, String)> {
    expected.iter().map(|(second, text)| (*second, text.to_string())).collect()
}

#[tokio::test(start_paused = true)]
async fn whoever_sends_large_files_sees_how_they_travel() {
    let pc = Machine::named("pc").start_alone().await;
    let stranger = iroh::SecretKey::generate().public();
    let (_folder, store, file) = file_of(100);
    let known = UnitFile { path: "known.json".into(), ..file_of(10).2 };
    pc.node.store.add(&*vec![7; 10 * MEGABYTE]).unwrap();
    let on_the_pc = |theirs| net::answer(&pc.node, stranger, theirs);
    let expected = [
        (5, "sending files, 89 MB left, at 2 MB/s"),
        (35, "sending files, 29 MB left, at 2 MB/s"),
        (50, "started"),
        (50, "infer: 0 steps"),
    ];
    assert_eq!(news_of_a_unit(&[known, file], &store, on_the_pc).await, news(&expected));
}

#[tokio::test(start_paused = true)]
async fn files_that_travel_in_a_moment_go_unnoticed() {
    let pc = Machine::named("pc").start_alone().await;
    let stranger = iroh::SecretKey::generate().public();
    let (_folder, store, file) = file_of(8);
    let on_the_pc = |theirs| net::answer(&pc.node, stranger, theirs);
    let expected = [(4, "started"), (4, "infer: 0 steps")];
    assert_eq!(news_of_a_unit(&[file], &store, on_the_pc).await, news(&expected));
}

#[tokio::test(start_paused = true)]
async fn large_results_are_seen_to_travel_too() {
    let (_theirs, their_store, result) = file_of(20);
    let (_ours, our_store, _) = file_of(0);
    let worker = async |mut theirs: Conversation| {
        assert!(matches!(theirs.hear().await.unwrap(), Message::AskForTurn(_)));
        theirs.say(&your_turn(1000.0)).await.unwrap();
        assert!(matches!(theirs.hear().await.unwrap(), Message::Run(_)));
        theirs.fetch_missing(&[], &their_store).await.unwrap();
        theirs.say(&Message::Started).await.unwrap();
        let results = vec![result.clone()];
        let outcome = Outcome::Finished {
            results: results.clone(),
            took: Took { seconds: 1.0, ..Took::default() },
        };
        theirs.say(&Message::Ended(outcome)).await.unwrap();
        theirs.hand_over(&results, &their_store).await.unwrap();
    };
    let expected = [(0, "started"), (5, "receiving results, 10 MB left, at 2 MB/s")];
    assert_eq!(news_of_a_unit(&[], &our_store, worker).await, news(&expected));
}

#[tokio::test]
async fn a_job_says_started_only_once_its_files_have_arrived() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    say(&connection, INTRODUCTION).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let job = laptop.start_job_on(&["friend"], JOB).await;
    let has_said_it = || has_said(&job, "on friend: started (cpu)");

    let mut conversation = wait_to_be_asked(&connection).await;
    conversation.say(&your_turn(1000.0)).await.unwrap();
    let Message::Run(unit) = conversation.hear().await.unwrap() else { panic!("no unit") };
    let (_folder, store, _) = file_of(0);
    conversation.fetch_missing(&unit.files, &store).await.unwrap();
    // Only this machine knows that the last of them is there.
    sleep(Duration::from_millis(200)).await;
    assert!(!has_said_it());
    conversation.say(&Message::Started).await.unwrap();
    wait_until("the news", has_said_it).await;
}

#[tokio::test]
async fn both_machines_write_down_how_fast_files_have_travelled() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    send_to_the_pc(&laptop, 30).await;
    let line = |machine: &SimulatedNode| machine.node.ledger.trusted_nodes().unwrap()[0].line;
    let is_written = || line(&laptop).sending.is_some() && line(&pc).receiving.is_some();
    wait_until("both of them to write it down", is_written).await;
}

/// Sends the pc a unit whose code takes this many megabytes.
async fn send_to_the_pc(laptop: &SimulatedNode, megabytes: usize) {
    let manifest = laptop.write_manifest(JOB);
    let code = manifest.with_file_name("code");
    fs::write(code.join("network.safetensors"), vec![7; megabytes * MEGABYTE]).unwrap();
    let (manifests, on) = (vec![manifest], vec!["pc".into()]);
    let submission = Submission { manifests, on, ..Submission::default() };
    laptop.command(Request::Submit(submission)).await.unwrap();
    let job = laptop.node.jobs.list().pop().unwrap();
    laptop.wait_for(job.number).await.unwrap();
}

#[tokio::test]
async fn each_owner_sees_how_fast_files_travel() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    // This is too little to tell.
    send_to_the_pc(&laptop, 1).await;
    for machine in [&laptop, &pc] {
        let shown = machine.command(Request::ShowPeers).await.unwrap();
        assert!(shown.contains("trusted, connected\n"), "{shown}");
    }
    send_to_the_pc(&laptop, 30).await;
    for (machine, direction) in [(&laptop, "B/s to it\n"), (&pc, "B/s from it\n")] {
        let shown = machine.command(Request::ShowPeers).await.unwrap();
        assert!(shown.contains(direction), "{shown}");
    }
    let shown = &Browser::open(&laptop).await.status().await["peers"][0];
    assert!(shown["sending"].as_str().unwrap().ends_with("B/s"), "{shown}");
    assert!(shown["receiving"].is_null(), "{shown}");

    pc.close().await;
    wait_until("the laptop to notice", || !laptop.is_connected_to(&pc)).await;
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    assert!(!shown.contains("B/s"), "{shown}");
}
