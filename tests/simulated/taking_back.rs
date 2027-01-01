//! Owners who take their machine back while others are using it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::Connection;
use mulo::availability::Availability;
use mulo::commands::Request;
use mulo::job::UnitFile;
use mulo::net;
use mulo::net::protocol::{Conversation, Message};
use mulo::settings::Changes;

use crate::names::{connect_again, connect_to, hear, say};
use crate::notices::wait_to_be_asked;
use crate::simulation::{Job, Machine, SimulatedNode, introduce, unit_with, wait_until, your_turn};
use crate::steady::on_a_steady_computer;

/// A unit takes two seconds, and a machine runs two of them at a time.
pub const LONG_UNITS: Job = Job {
    run: r#"["train", "4000"]"#,
    work: "kind = \"map\"\nunits = 4",
    limits: "cpus = 2",
    verify: "",
};

pub async fn share(machine: &SimulatedNode, changes: Changes) -> String {
    machine.command(Request::Share(changes)).await.unwrap()
}

pub async fn take_back(machine: &SimulatedNode, time: &str) -> String {
    share(machine, Changes { stop_in: Some(time.parse().unwrap()), ..Default::default() }).await
}

pub async fn lend_again(machine: &SimulatedNode) -> String {
    share(machine, Changes { hours: Some("always".parse().unwrap()), ..Default::default() }).await
}

/// A laptop that has sent a job, and a pc that is running two of its units.
async fn laptop_and_busy_pc() -> (SimulatedNode, SimulatedNode, u32) {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job(LONG_UNITS).number;
    wait_until("the pc to be busy", || pc.node.queue.units_of_others().len() == 2).await;
    (laptop, pc, job)
}

#[tokio::test]
async fn units_of_others_stop_when_the_owner_takes_the_machine_back() {
    on_a_steady_computer(|| async {
        let (laptop, pc, job) = laptop_and_busy_pc().await;
        let start = Instant::now();
        let answer = take_back(&pc, "1s").await;
        assert!(answer.contains("  hours      always, but only until "), "{answer}");

        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(pc.node.queue.units_of_others().len(), 2, "they have half a second more");
        wait_until("the pc to stop", || pc.node.queue.units_of_others().is_empty()).await;
        assert!(start.elapsed() < Duration::from_millis(1300), "{:?}", start.elapsed());

        let job = laptop.wait_for(job).await.unwrap();
        assert_eq!(job.times_shown("pc has stopped unit"), 2, "{:?}", job.lines);
        assert!(job.results.join("unit-3").exists(), "others have done its units");
    })
    .await;
}

#[tokio::test]
async fn being_taken_back_is_not_a_failure() {
    let (laptop, pc, job) = laptop_and_busy_pc().await;
    take_back(&pc, "0s").await;
    let job = laptop.wait_for(job).await.unwrap();
    assert_eq!(job.times_shown("pc has stopped unit"), 2, "{:?}", job.lines);
    assert!(!job.has_shown("failed"), "{:?}", job.lines);
}

#[tokio::test]
async fn nobody_is_charged_for_a_unit_that_was_interrupted() {
    let (laptop, pc, job) = laptop_and_busy_pc().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    take_back(&pc, "0s").await;
    laptop.wait_for(job).await.unwrap();
    assert_eq!(pc.history_with(&laptop).given, 0.0);
    assert_eq!(laptop.history_with(&pc).received, 0.0);
}

/// To the others this looks like a machine that was taken back, and not like
/// one that has lost power.
#[tokio::test]
async fn a_node_that_is_closed_has_not_failed() {
    let (laptop, pc, job) = laptop_and_busy_pc().await;
    pc.close().await;
    let job = laptop.wait_for(job).await.unwrap();
    assert_eq!(job.times_shown("pc has stopped unit"), 2, "{:?}", job.lines);
    assert!(!job.has_shown("failed"), "{:?}", job.lines);
    assert_eq!(pc.history_with(&laptop).given, 0.0);
}

/// It has two connections, like two nodes that have called each other. So after
/// the first goodbye we ask it again.
#[tokio::test]
async fn a_node_that_is_closed_while_we_ask_for_a_turn_has_not_failed() {
    let laptop = Machine::named("laptop").start().await;
    let (us, first) = connect_to(&laptop).await;
    let second = connect_again(&us, &laptop).await;
    for connection in [first, second] {
        assert_eq!(hear(&connection).await, "welcome");
        assert!(hear(&connection).await.contains("laptop"));
        tokio::spawn(async move {
            wait_to_be_asked(&connection).await;
            connection.close(0_u32.into(), b"");
        });
    }
    let job = laptop.submit(Job { run: r#"["train", "200"]"#, ..LONG_UNITS }).await.unwrap();
    assert!(!job.has_shown("not using friend"), "{:?}", job.lines);
}

#[tokio::test]
async fn a_stop_survives_a_restart() {
    let pc = Machine::named("pc").start().await;
    take_back(&pc, "0s").await;
    let pc = pc.crash_and_start_again().await;
    assert_eq!(pc.node.queue.availability(), Availability::NotNow);

    let shown = share(&pc, Changes::default()).await;
    assert!(shown.contains("always, but you have taken the machine back"), "{shown}");
    assert!(shown.contains("run \"mulo share --hours always\""), "{shown}");
    let shown = lend_again(&pc).await;
    assert!(shown.contains("  hours      always\n"), "{shown}");
    assert_eq!(pc.node.queue.availability(), Availability::Always);
}

#[tokio::test]
async fn the_jobs_of_the_owner_go_on() {
    let pc = Machine::named("pc").start().await;
    let job = pc.start_job(Job { run: r#"["train", "1000"]"#, ..LONG_UNITS });
    tokio::time::sleep(Duration::from_millis(200)).await;
    take_back(&pc, "0s").await;
    let job = pc.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 4, "{:?}", job.lines);
}

/// Otherwise a large file could keep the machine busy for a long time.
#[tokio::test]
async fn a_unit_stops_even_if_its_files_are_still_arriving() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    let (hash, size) = laptop.node.store.add(&b"a large file"[..]).unwrap();
    let unit = unit_with(&[UnitFile { path: "in/data.npy".into(), hash, size }]);

    let (mut ours, theirs) = Conversation::within_this_node();
    let send_no_files = async {
        ours.say(&Message::AskForTurn(unit.needs.clone())).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
        ours.say(&Message::Run(Box::new(unit.clone()))).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::SendFiles(_)));
        take_back(&pc, "0s").await;
        assert!(matches!(ours.hear().await.unwrap(), Message::TakenBack));
    };
    let serving = net::answer(&pc.node, laptop.node.id, theirs);
    let (served, ()) = tokio::join!(serving, send_no_files);
    served.unwrap();
}

/// A node that grants every turn, and stops every unit as soon as it gets it.
/// Then it says at once that it is lent again.
async fn take_back_every_unit(connection: Connection) -> u32 {
    let mut stopped = 0;
    while let Ok((to, from)) = connection.accept_bi().await {
        let mut conversation = Conversation::new(from, to, Arc::default());
        let Ok(Message::AskForTurn(_)) = conversation.hear().await else { continue };
        conversation.say(&your_turn(100_000.0)).await.unwrap();
        if let Ok(Message::Run(_)) = conversation.hear().await {
            stopped += 1;
            conversation.say(&Message::TakenBack).await.unwrap();
            for lent_for in ["\"0s\"", "null"] {
                let news = format!(r#"{{"name": "pc", "lent_for": {lent_for}, "alone": "never"}}"#);
                say(&connection, news.as_bytes()).await;
            }
        }
    }
    stopped
}

#[tokio::test]
async fn a_machine_that_is_always_taken_back_cannot_block_a_job() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let faulty = tokio::spawn(take_back_every_unit(connection.clone()));

    let job = laptop.submit(Job { run: r#"["train", "1000"]"#, ..LONG_UNITS }).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 4, "{:?}", job.lines);
    connection.close(0_u32.into(), b"");
    // The laptop may have given it another unit before the first came back.
    let stopped = faulty.await.unwrap();
    assert!((1..=3).contains(&stopped), "it was given {stopped} units");
}
