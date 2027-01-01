//! Owners who say in advance when they take their machine back, and those who
//! hear it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::TimeDelta;
use iroh::endpoint::Connection;
use mulo::availability::Availability;
use mulo::commands::Request;
use mulo::net::protocol::{Conversation, Message};
use mulo::runner::fake::Behaviour;
use mulo::settings::Changes;
use tokio::time::timeout;

use crate::names::{connect_to, say};
use crate::simulation::{
    FinishedJob, Job, Machine, SimulatedNode, an_offer, done_so_far, has_said, introduce,
    wait_until, wait_until_seen,
};
use crate::taking_back::{lend_again, share, take_back};

/// A unit takes three seconds, and a machine runs two of them at a time.
const JOB: Job = Job {
    run: r#"["train", "6000"]"#,
    work: "kind = \"map\"\nunits = 8",
    limits: "cpus = 2",
    verify: "",
};

async fn laptop_and(pc: Machine) -> (SimulatedNode, SimulatedNode) {
    let (laptop, pc) = (Machine::named("laptop").start().await, pc.start().await);
    introduce(&laptop, &pc).await;
    (laptop, pc)
}

/// Waits until the terminal says this about the only other machine.
pub async fn wait_to_see(machine: &SimulatedNode, state: &str) {
    let is_shown = || async move {
        let shown = machine.command(Request::ShowPeers).await.unwrap();
        shown.contains(state)
    };
    wait_until_seen(state, is_shown).await;
}

#[tokio::test]
async fn whoever_connects_later_hears_the_notice_too() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    take_back(&pc, "10m").await;
    introduce(&laptop, &pc).await;
    wait_to_see(&laptop, "  trusted, connected, lent until ").await;
    let said = pc.node.queue.availability();
    let heard = laptop.node.network.availability_of(pc.node.id);
    let (Availability::Until(end), Availability::Until(heard_end)) = (said, heard) else {
        panic!("the pc has said {said:?}, and the laptop has heard {heard:?}");
    };
    assert!((heard_end - end).abs() < TimeDelta::seconds(5), "{end} became {heard_end}");

    take_back(&pc, "0s").await;
    wait_to_see(&laptop, "  trusted, connected, not lent at the moment").await;
    lend_again(&pc).await;
    wait_until("the end of the notice", || {
        laptop.node.network.availability_of(pc.node.id) == Availability::Always
    })
    .await;
}

/// Runs a job on a laptop and on this pc. After the first units, the pc has time
/// for one or two more, but not for others after them.
async fn run_with_a_notice(pc: Machine) -> FinishedJob {
    let (laptop, pc) = laptop_and(pc).await;
    let job = laptop.start_job(JOB);
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    take_back(&pc, "5s").await;
    laptop.wait_for(job.number).await.unwrap()
}

#[tokio::test]
async fn a_machine_gets_no_unit_that_would_not_end_in_time() {
    let job = run_with_a_notice(Machine::named("pc")).await;
    assert!(!job.has_shown("pc has stopped"), "{:?}", job.lines);
    assert_eq!(job.times_shown("not using pc: it is lent until "), 1, "{:?}", job.lines);
    assert_eq!(job.times_shown(", and a unit takes about 3 seconds"), 1, "{:?}", job.lines);
}

/// This one says that it is ten times faster than it is, so a unit should take
/// less than a second.
#[tokio::test]
async fn how_long_its_units_took_says_more_about_a_machine_than_its_speed() {
    let behaviour = Behaviour::ExaggeratesItsSpeed;
    let job = run_with_a_notice(Machine { behaviour, ..Machine::named("pc") }).await;
    assert!(!job.has_shown("pc has stopped"), "{:?}", job.lines);
    assert_eq!(job.times_shown("not using pc: it is lent until "), 1, "{:?}", job.lines);
}

#[tokio::test]
async fn a_machine_that_did_nothing_yet_is_judged_by_its_speed() {
    let (laptop, pc) = laptop_and(Machine::named("pc")).await;
    take_back(&pc, "0s").await;
    let job = laptop.start_job(JOB);
    wait_until("the first result", || done_so_far(&job) >= 1).await;

    let (hours, stop_in) = ("always".parse().ok(), "2s".parse().ok());
    share(&pc, Changes { hours, stop_in, ..Default::default() }).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("pc"), 0, "{:?}", job.lines);
    assert!(job.has_shown("not using pc: it is lent until "), "{:?}", job.lines);
}

/// It had refused before, and whoever refuses is only asked again after a
/// minute.
#[tokio::test]
async fn a_machine_that_is_lent_again_is_used_at_once() {
    let (laptop, pc) = laptop_and(Machine::named("pc")).await;
    take_back(&pc, "0s").await;
    let job = laptop.start_job_on(&["pc"], Job { run: r#"["infer"]"#, ..JOB }).await;
    let is_refused = || has_said(&job, "not using pc: its owner is not lending it");
    wait_until("its refusal", is_refused).await;

    lend_again(&pc).await;
    let start = Instant::now();
    laptop.wait_for(job.number).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// Waits until a machine asks us for a turn.
pub async fn wait_to_be_asked(connection: &Connection) -> Conversation {
    wait_for_question(connection, |message| matches!(message, Message::AskForTurn(_))).await
}

/// Waits until a machine asks us this. It has other questions too, and we only answer
/// what we could do for a unit.
pub async fn wait_for_question(
    connection: &Connection,
    is_this: impl Fn(&Message) -> bool,
) -> Conversation {
    let listen = async {
        loop {
            let (to, from) = connection.accept_bi().await.unwrap();
            let mut conversation = Conversation::new(from, to, Arc::default());
            let question = conversation.hear().await.unwrap();
            if is_this(&question) {
                return conversation;
            }
            if matches!(question, Message::AskForOffer(_)) {
                conversation.say(&an_offer(1000.0)).await.unwrap();
            }
        }
    };
    timeout(Duration::from_secs(10), listen).await.expect("nobody asks")
}

/// A refusal and the news that it is out of date may cross on the way, because
/// they travel on different streams.
#[tokio::test]
async fn a_refusal_that_arrives_after_better_news_does_not_count() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    let heard = || laptop.node.network.availability_of(us.id());
    say(&connection, br#"{"name": "friend", "lent_for": "0s", "alone": "never"}"#).await;
    wait_until("the notice", || heard() == Availability::NotNow).await;

    let _job = laptop.start_job_on(&["friend"], JOB).await;
    let mut question = wait_to_be_asked(&connection).await;
    say(&connection, br#"{"name": "friend", "lent_for": null, "alone": "never"}"#).await;
    wait_until("the better news", || heard() == Availability::Always).await;
    question.say(&Message::Refuse { reason: "not now".into() }).await.unwrap();
    wait_to_be_asked(&connection).await;
}

#[tokio::test]
async fn an_absurd_notice_does_no_harm() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    let has_heard = |expected| {
        let heard = || laptop.node.network.availability_of(us.id());
        wait_until("the laptop to hear it", move || heard() == expected)
    };
    let absurd = ["\"soon\"", "\"-5m\"", "\"99999999999999999999h\"", "600", "[]", "{}"];
    let far_away = [r#""18446744073709551615s""#, r#""25h""#];
    for lent_for in absurd.iter().chain(&far_away) {
        say(&connection, br#"{"name": "pc", "lent_for": "0s", "alone": "never"}"#).await;
        has_heard(Availability::NotNow).await;
        let notice = format!(r#"{{"name": "pc", "lent_for": {lent_for}, "alone": "never"}}"#);
        say(&connection, notice.as_bytes()).await;
        if absurd.contains(lent_for) {
            say(&connection, br#"{"name": "pc", "lent_for": null, "alone": "never"}"#).await;
        }
        has_heard(Availability::Always).await;
    }
}
