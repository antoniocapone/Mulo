//! What happens while someone waits. These tests have a clock of their own, on
//! which hours pass at once.

use std::time::Duration;

use mulo::job::Limits;
use mulo::net::protocol::{Conversation, Message};
use mulo::settings::Changes;
use mulo::worker;
use tokio::time::sleep;

use crate::simulation::{Job, Machine};

const JOB: Job =
    Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 2", limits: "", verify: "" };

#[tokio::test(start_paused = true)]
async fn a_machine_that_refused_is_asked_again_in_case_its_owner_lends_more() {
    let laptop = Machine::named("laptop").start_alone().await;
    let change_of_mind = async {
        sleep(Duration::from_secs(300)).await;
        let longer = Changes { longest: Some("3h".parse().unwrap()), ..Default::default() };
        laptop.node.share(&longer).unwrap();
    };
    let long_units = Job { limits: "timeout = \"2h\"", ..JOB };
    let (job, ()) = tokio::join!(laptop.submit(long_units), change_of_mind);
    let job = job.unwrap();
    assert_eq!(job.times_shown("not using laptop: it lends itself for 1h at most"), 1);
    assert_eq!(job.times_shown("waiting for a node that can run this job"), 1);
    assert_eq!(job.units_started_on("laptop"), 2);
}

#[tokio::test(start_paused = true)]
async fn whoever_waits_for_a_busy_machine_knows_why_nothing_happens() {
    let laptop = Machine::named("laptop").start_alone().await;
    let long = Job { run: r#"["train", "100000"]"#, limits: "cpus = 4", ..JOB };
    let later = async {
        sleep(Duration::from_secs(1)).await;
        laptop.submit(JOB).await
    };
    let (_, job) = tokio::join!(laptop.submit(long), later);
    assert!(job.unwrap().has_shown("waiting for our turn on laptop"));
}

#[tokio::test(start_paused = true)]
async fn whoever_gets_a_turn_and_does_not_use_it_loses_it() {
    let laptop = Machine::named("laptop").start_alone().await;
    let stranger = iroh::SecretKey::generate().public();
    let (mut ours, theirs) = Conversation::within_this_node();
    let serving = worker::serve(&laptop.node, stranger, theirs);
    let hogging = async {
        let limits = Limits { cpus: 4, ..Default::default() };
        ours.say(&Message::AskForTurn { image: "fake".into(), limits }).await.unwrap();
        assert!(matches!(ours.hear().await.unwrap(), Message::YourTurn(_)));
        // It never says which unit to run.
        ours
    };
    let (result, _ours) = tokio::join!(serving, hogging);
    result.unwrap();
    laptop.submit(Job { limits: "cpus = 4", ..JOB }).await.unwrap();
}
