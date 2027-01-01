//! Machines that we trust, but whose program was made to do harm.

use std::fs;
use std::sync::Arc;

use iroh::endpoint::Connection;
use mulo::job::UnitFile;
use mulo::net::protocol::{Conversation, Message};
use mulo::quantity::Size;
use mulo::runner::fake::STATE;
use mulo::runner::{Outcome, Took};
use mulo::store::Store;
use safetensors::{Dtype, tensor::TensorView};
use tokio::task::JoinHandle;

use crate::cheaters::TRAINING;
use crate::names::{INTRODUCTION, connect_to, say};
use crate::simulation::{
    FinishedJob, Job, Machine, SimulatedNode, an_offer, wait_until, your_turn,
};

const UNITS: Job = Job {
    run: r#"["train", "200"]"#,
    work: "kind = \"map\"\nunits = 6",
    limits: "cpus = 1",
    verify: "",
};

/// The name and the content of a file that such a machine gives back.
pub type File = (String, Vec<u8>);

pub fn finish_with(files: &[File], store: &Store) -> Outcome {
    let keep = |(path, content): &File| {
        let (hash, size) = store.add(content.as_slice()).unwrap();
        UnitFile { path: path.clone(), hash, size }
    };
    Outcome::Finished {
        results: files.iter().map(keep).collect(),
        took: Took { seconds: 1.0, ..Took::default() },
    }
}

/// Accepts every unit, and at once ends it in this way. If it is late, the other side has
/// given up in the meantime, but there will be other units.
async fn end_every_unit(connection: Connection, mut end: impl FnMut(&Store) -> Outcome) {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path().into(), Size::gigabytes(1)).unwrap());
    while let Ok((to, from)) = connection.accept_bi().await {
        let mut conversation = Conversation::new(from, to, Arc::default());
        // So fast that it is always the first to get a unit.
        let answer = match conversation.hear().await {
            Ok(Message::AskForOffer(_)) => an_offer(100_000.0),
            Ok(Message::AskForTurn(_)) => your_turn(100_000.0),
            _ => continue,
        };
        let Ok(()) = conversation.say(&answer).await else { continue };
        let Ok(Message::Run(_)) = conversation.hear().await else { continue };
        let end = end(&store);
        let ended = Message::Ended(end.clone());
        for message in [Message::SendFiles(Vec::new()), Message::Started, ended] {
            let _ = conversation.say(&message).await;
        }
        let store = store.clone();
        tokio::spawn(async move {
            // The other side may refuse the results before it has seen them.
            if let Outcome::Finished { results, .. } = end {
                let _ = conversation.hand_over(&results, &store).await;
            }
            let _ = conversation.hear().await;
        });
    }
}

/// A laptop that also trusts such a machine, which it calls `friend`.
pub async fn laptop_with_a_saboteur(
    end: impl FnMut(&Store) -> Outcome + Send + 'static,
) -> (SimulatedNode, JoinHandle<()>) {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    say(&connection, INTRODUCTION).await;
    wait_until("the connection", || !laptop.node.network.connected().is_empty()).await;
    let saboteur = async move {
        end_every_unit(connection, end).await;
        drop(us);
    };
    (laptop, tokio::spawn(saboteur))
}

/// Runs a job on such a laptop.
async fn run(job: Job<'_>, end: impl FnMut(&Store) -> Outcome + Send + 'static) -> FinishedJob {
    let (laptop, saboteur) = laptop_with_a_saboteur(end).await;
    let job = laptop.submit(job).await.expect("one machine cannot stop the job of another");
    laptop.node.network.close().await;
    saboteur.await.unwrap();
    job
}

#[tokio::test]
async fn results_with_impossible_names_harm_nobody() {
    let too_long = format!("{}.json", "x".repeat(300));
    for names in [
        &["scores.json/"][..],
        &["a.json", "a.json"],
        &["a.json", "a.json/b.json"],
        &["a\0.json"],
        &[&too_long],
    ] {
        let files: Vec<File> =
            names.iter().map(|name| (name.to_string(), b"{}".to_vec())).collect();
        let job = run(UNITS, move |store| finish_with(&files, store)).await;
        assert!(job.has_shown("friend failed to do unit"), "{names:?}: {:?}", job.lines);
        assert_eq!(job.units_started_on("laptop"), 6, "{names:?}: {:?}", job.lines);
    }
}

#[tokio::test]
async fn a_machine_where_every_unit_fails_does_not_stop_the_job() {
    let job = run(UNITS, |_| Outcome::failed("no luck")).await;
    assert!(job.has_shown("not using friend: unit"), "{:?}", job.lines);
    assert_eq!(job.units_started_on("laptop"), 6, "{:?}", job.lines);
}

/// Makes the file that a unit gives back.
type Make = fn(u32) -> File;

/// A state with a single number, which has this name.
fn state_with(name: &str) -> Vec<u8> {
    let number = TensorView::new(Dtype::F32, vec![1], &[0; 4]).unwrap();
    safetensors::serialize([(name, number)], None).unwrap()
}

#[tokio::test]
async fn states_that_cannot_be_averaged_do_not_stop_a_training() {
    let no_state = |_| ("scores.json".to_owned(), b"{}".to_vec());
    let no_network = |_| (STATE.to_owned(), b"not a network".to_vec());
    let another_every_time = |unit| (STATE.to_owned(), state_with(&format!("weight {unit}")));
    let kinds: [(Make, &str); 3] = [
        (no_state, "it did not write its state, state.safetensors"),
        (no_network, "its state, state.safetensors, cannot be averaged: it is not in the"),
        (another_every_time, "its state has \"weight 0\" F32 [1], unlike that of unit"),
    ];
    for (make, reason) in kinds {
        let mut units = 0..;
        let give_back = move |store: &Store| finish_with(&[make(units.next().unwrap())], store);
        let job = run(TRAINING, give_back).await;
        assert!(job.has_shown(reason), "{:?}", job.lines);
        assert!(job.has_shown("always fails there"), "{:?}", job.lines);
    }
}

/// Only the job knows what it should be like.
#[tokio::test]
async fn a_state_that_is_not_averaged_may_be_anything() {
    let anything = |store: &Store| finish_with(&[(STATE.to_owned(), b"anything".to_vec())], store);
    let (laptop, _saboteur) = laptop_with_a_saboteur(anything).await;
    let one_unit = TRAINING.work.replace("units = 4", "units = 1");
    let job = laptop.start_job_on(&["friend"], Job { work: &one_unit, ..TRAINING }).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(fs::read(job.results.join("state").join(STATE)).unwrap(), b"anything");
}

#[tokio::test]
async fn the_reason_of_a_failure_cannot_take_control_of_the_terminal() {
    let reason = format!("\x1b[2J\x1b]0;a title\x07{}", "endless\n".repeat(100_000));
    let job = run(UNITS, move |_| Outcome::failed(reason.clone())).await;
    let shown = job.lines.join("\n");
    assert!(shown.contains("endless") && !shown.contains(['\x1b', '\x07']), "{shown}");
    assert!(shown.len() < 100_000, "it takes {} letters", shown.len());
}
