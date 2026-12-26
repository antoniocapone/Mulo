//! Machines that we trust, but whose program was made to do harm.

use std::sync::Arc;

use iroh::endpoint::Connection;
use mulo::job::UnitFile;
use mulo::net::protocol::{Conversation, Message};
use mulo::runner::Outcome;

use crate::names::connect_to;
use crate::simulation::{FinishedJob, Job, Machine, wait_until, your_turn};

const UNITS: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 1",
    verify: "",
};

/// Accepts every unit, and at once says that it ended like this.
async fn end_every_unit(connection: Connection, end: Outcome) {
    while let Ok((to, from)) = connection.accept_bi().await {
        let mut conversation = Conversation::new(from, to, Arc::default());
        let Ok(Message::AskForTurn(_)) = conversation.hear().await else { continue };
        // So fast that it is always the first to get a unit.
        conversation.say(&your_turn(100_000.0)).await.unwrap();
        let Ok(Message::Run(_)) = conversation.hear().await else { continue };
        let ended = Message::Ended(end.clone());
        for message in [Message::SendFiles(Vec::new()), Message::Started, ended] {
            conversation.say(&message).await.unwrap();
        }
        // It hears what the other side thinks of this, and goes on.
        let _ = conversation.hear().await;
    }
}

/// Runs a job on a laptop that also trusts such a machine.
async fn job_with_a_saboteur(end: Outcome) -> FinishedJob {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let saboteur = tokio::spawn(end_every_unit(connection.clone(), end));
    let job = laptop.submit(UNITS).await.expect("one machine cannot stop the job of another");
    assert_eq!(job.units_started_on("laptop"), 6, "{:?}", job.lines);
    connection.close(0_u32.into(), b"");
    saboteur.await.unwrap();
    job
}

#[tokio::test]
async fn results_with_impossible_names_harm_nobody() {
    for names in [&["scores.json/"][..], &["a.json", "a.json"], &["a.json", "a.json/b.json"]] {
        let hash = "0".repeat(64).parse().unwrap();
        let result = |name: &&str| UnitFile { path: name.to_string(), hash, size: 1 };
        let results = names.iter().map(result).collect();
        let job = job_with_a_saboteur(Outcome::Finished { results, seconds: 1.0 }).await;
        assert!(job.has_shown("friend failed to do unit"), "{names:?}: {:?}", job.lines);
    }
}

#[tokio::test]
async fn a_machine_where_every_unit_fails_does_not_stop_the_job() {
    let job = job_with_a_saboteur(Outcome::Failed { reason: "no luck".into() }).await;
    assert!(job.has_shown("not using friend: unit"), "{:?}", job.lines);
}

#[tokio::test]
async fn the_reason_of_a_failure_cannot_take_control_of_the_terminal() {
    let reason = format!("\x1b[2J\x1b]0;a title\x07{}", "endless\n".repeat(100_000));
    let job = job_with_a_saboteur(Outcome::Failed { reason }).await;
    let shown = job.lines.join("\n");
    assert!(shown.contains("endless") && !shown.contains(['\x1b', '\x07']), "{shown}");
    assert!(shown.len() < 100_000, "it takes {} letters", shown.len());
}
