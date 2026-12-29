//! Testing how fast the lines between machines are.

use std::time::Duration;

use iroh::endpoint::Connection;
use mulo::commands::Request;
use mulo::net::protocol::{Conversation, Message};
use mulo::net::speed::Line;
use mulo::net::{self, line};
use serde_json::Value;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};

use crate::names::{connect_to, say};
use crate::notices::wait_for_question;
use crate::page::Browser;
use crate::simulation::{Machine, SimulatedNode, introduce, wait_until};
use crate::speed::{MEGABYTE, over_a_line};
use crate::taking_back::take_back;

const NO_TEST: &str = "no test, because it would slow down the files of a job";

async fn test_lines(owner: &SimulatedNode, machines: &[&str]) -> String {
    let machines = machines.iter().map(|name| name.to_string()).collect();
    owner.command(Request::TestLines { machines }).await.unwrap()
}

fn is_about(speed: Option<u64>, megabytes: usize) -> bool {
    let ratio = speed.unwrap() as f64 / (megabytes * MEGABYTE) as f64;
    (0.95..1.05).contains(&ratio)
}

#[tokio::test(start_paused = true)]
async fn a_slow_line_is_measured_in_both_directions() {
    let pc = Machine::named("pc").start_alone().await;
    let laptop = iroh::SecretKey::generate().public();
    let (mut ours, theirs) = over_a_line(10 * MEGABYTE, 2 * MEGABYTE);
    let start = Instant::now();
    let (tested, answered) =
        tokio::join!(line::test(&mut ours), net::answer(&pc.node, laptop, theirs));
    answered.unwrap();
    let (line, answers_in) = tested.unwrap();
    assert!(is_about(line.sending, 10) && is_about(line.receiving, 2), "{line:?}");
    assert!(answers_in < Duration::from_millis(5), "{answers_in:?}");
    // Each direction needs two good measures, of half a second each.
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());

    // The pc knows it now too, from its own side.
    let known = pc.node.network.traffic_with(laptop).line();
    assert_eq!(known, Line { sending: line.receiving, receiving: line.sending });
}

/// Connects to a machine as a friend that is no node, at the end of a line that
/// carries this many megabytes in a second. Says when its test began, and when it
/// ended.
async fn friend_with_a_line(
    laptop: &SimulatedNode,
    name: &str,
    megabytes: usize,
) -> (iroh::Endpoint, JoinHandle<(Instant, Instant)>) {
    let (us, connection) = connect_to(laptop).await;
    let introduction = format!(r#"{{"name": "{name}", "lent_for": null, "revision": 1}}"#);
    say(&connection, introduction.as_bytes()).await;
    let node = &laptop.node;
    let is_known = || node.network.connected().contains(&us.id()) && node.name_of(us.id()) == name;
    wait_until("the laptop to know its friend", is_known).await;
    (us, tokio::spawn(take_part(connection, (megabytes * MEGABYTE) as u64)))
}

async fn take_part(connection: Connection, speed: u64) -> (Instant, Instant) {
    let is_test = |message: &Message| matches!(message, Message::TestLine);
    let mut conversation = wait_for_question(&connection, is_test).await;
    let start = Instant::now();
    conversation.say(&Message::Ready).await.unwrap();
    while let Ok(Message::SendBytes(size)) = conversation.hear().await {
        conversation.send_nothing(1).await.unwrap();
        sleep(Duration::from_secs_f64(size as f64 / speed as f64)).await;
        // Whoever has asked may be gone by now.
        let _ = conversation.send_nothing(size - 1).await;
    }
    let end = Instant::now();
    let _ = conversation.say(&Message::Measured { speed }).await;
    // The laptop has to hear it before the connection ends.
    let _ = conversation.hear().await;
    (start, end)
}

#[tokio::test]
async fn machines_are_tested_one_at_a_time_and_shown_from_the_fastest() {
    let laptop = Machine::named("laptop").start().await;
    let (_slow, slow) = friend_with_a_line(&laptop, "slow one", 1).await;
    let (_fast, fast) = friend_with_a_line(&laptop, "fast one", 10).await;
    let shown = test_lines(&laptop, &[]).await;
    let (first, second) = shown.split_once('\n').unwrap();
    assert!(first.starts_with("fast one ") && first.contains("   10 MB/s to it"), "{shown}");
    assert!(second.starts_with("slow one ") && second.contains("    1 MB/s to it"), "{shown}");
    assert!(shown.lines().all(|line| line.contains(" from it   answers in ")), "{shown}");

    let (slow, fast) = (slow.await.unwrap(), fast.await.unwrap());
    assert!(slow.1 <= fast.0 || fast.1 <= slow.0, "both at once: {slow:?} and {fast:?}");
}

#[tokio::test]
async fn files_that_are_travelling_are_not_disturbed() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    // As if a job had been sending its files for a while.
    let traffic = laptop.node.network.traffic_with(pc.node.id);
    traffic.learn(Line { sending: Some(5 << 20), receiving: None });
    let files = traffic.sending.start(1 << 30);
    let shown = test_lines(&laptop, &[]).await;
    assert_eq!(shown, format!("{:<20}   5 MB/s to it   {NO_TEST}", "pc"));
    drop(files);

    // The files of a third machine count as well.
    let another = pc.node.network.traffic_with(iroh::SecretKey::generate().public());
    let files = another.receiving.start(1 << 30);
    let shown = test_lines(&laptop, &["pc"]).await;
    assert!(shown.ends_with("the files of a job are travelling there"), "{shown}");
    drop(files);
    let shown = test_lines(&laptop, &["pc"]).await;
    assert!(shown.contains("/s from it   answers in "), "{shown}");
}

#[tokio::test]
async fn a_test_ends_as_soon_as_real_files_begin_to_travel() {
    let laptop = Machine::named("laptop").start().await;
    let (us, _) = friend_with_a_line(&laptop, "friend", 1).await;
    let traffic = laptop.node.network.traffic_with(us.id());
    let send_files = async {
        sleep(Duration::from_millis(300)).await;
        let _files = traffic.sending.start(1 << 30);
        sleep(Duration::from_secs(1)).await;
    };
    let test = async {
        let start = Instant::now();
        (test_lines(&laptop, &["friend"]).await, start.elapsed())
    };
    let ((shown, time), ()) = tokio::join!(test, send_files);
    assert!(shown.ends_with(NO_TEST), "{shown}");
    assert!(time < Duration::from_secs(1), "{time:?}");
}

/// Asks a machine to test the line with us, and returns its answer.
async fn ask_for_a_test(pc: &SimulatedNode) -> (Conversation, Message) {
    let (mut ours, theirs) = over_a_line(10 * MEGABYTE, 10 * MEGABYTE);
    let (node, stranger) = (pc.node.clone(), iroh::SecretKey::generate().public());
    tokio::spawn(async move { net::answer(&node, stranger, theirs).await });
    ours.say(&Message::TestLine).await.unwrap();
    let answer = ours.hear().await.unwrap();
    (ours, answer)
}

#[tokio::test(start_paused = true)]
async fn nobody_can_keep_a_line_busy_with_tests() {
    let pc = Machine::named("pc").start_alone().await;
    let start = Instant::now();
    let (mut greedy, answer) = ask_for_a_test(&pc).await;
    assert!(matches!(answer, Message::Ready));
    let (_, answer) = ask_for_a_test(&pc).await;
    assert!(matches!(answer, Message::Refuse { reason } if reason.contains("another line")));

    // Whoever never has enough is stopped, and then the line is free for as long.
    while greedy.fetch_nothing(1 << 20).await.is_ok() {}
    let seconds = |time: Duration| time.as_secs_f64().round();
    assert_eq!(seconds(start.elapsed()), 10.0);
    let (_, answer) = ask_for_a_test(&pc).await;
    assert!(matches!(answer, Message::Ready));
    assert_eq!(seconds(start.elapsed()), 20.0);
}

#[tokio::test]
async fn a_machine_that_is_not_lent_is_left_alone() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    take_back(&pc, "0s").await;
    let shown = test_lines(&laptop, &["pc"]).await;
    assert!(shown.ends_with("it is not lent at the moment"), "{shown}");
}

/// Both machines remember a test, whoever has asked for it.
#[tokio::test]
async fn what_a_test_has_found_is_still_known_after_a_restart() {
    let laptop = Machine::doomed("laptop").start().await;
    let pc = Machine::doomed("pc").start().await;
    introduce(&laptop, &pc).await;
    test_lines(&laptop, &["pc"]).await;
    let known = |one: &SimulatedNode, other: &SimulatedNode| {
        one.node.network.traffic_with(other.node.id).line()
    };
    let (ours, theirs) = (known(&laptop, &pc), known(&pc, &laptop));
    assert!(ours.sending.is_some() && ours.receiving.is_some(), "{ours:?}");
    assert_eq!(theirs, Line { sending: ours.receiving, receiving: ours.sending });

    let laptop = laptop.crash_and_start_again().await;
    wait_until("the machines to meet again", || laptop.is_connected_to(&pc)).await;
    assert_eq!(known(&laptop, &pc), ours);
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    assert!(shown.contains("/s to it, ") && shown.contains("/s from it\n"), "{shown}");
}

#[tokio::test]
async fn a_line_that_cannot_be_tested_says_why() {
    let laptop = Machine::named("laptop").start().await;
    let nobody = laptop.command(Request::TestLines { machines: Vec::new() }).await.unwrap_err();
    assert!(nobody.contains("no other machine can be reached"), "{nobody}");

    // This one says nothing about its revision, as in the first version of Mulo.
    let (us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "old pc", "lent_for": null}"#).await;
    let is_known = || laptop.node.name_of(us.id()) == "old pc";
    wait_until("the laptop to hear our name", is_known).await;
    let gone = iroh::SecretKey::generate().public();
    laptop.node.ledger.trust(gone, "tablet", None).unwrap();
    for (machine, reason) in [
        ("laptop", "there is no line to this machine itself"),
        ("old pc", "it has an older version of Mulo, which cannot test lines: update it"),
        ("tablet", "it cannot be reached now"),
    ] {
        assert_eq!(test_lines(&laptop, &[machine]).await, format!("{machine:<20} {reason}"));
    }
}

#[tokio::test]
async fn the_page_can_test_the_lines_too() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    assert_eq!(page.ask("/lines").await, Value::Array(Vec::new()));
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let lines = page.ask("/lines").await;
    assert_eq!(lines[0]["name"], "pc", "{lines}");
    for (what, unit) in [("sending", "B/s"), ("receiving", "B/s"), ("answers_in", " ms")] {
        assert!(lines[0][what].as_str().unwrap().ends_with(unit), "{lines}");
    }
    assert!(lines[0]["trouble"].is_null(), "{lines}");
}
