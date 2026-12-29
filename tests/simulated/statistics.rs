//! What machines say about themselves, and what their owners hide.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use mulo::commands::Request;
use mulo::load::Detail;
use mulo::net::fingerprint;
use mulo::net::protocol::Message;
use mulo::settings::Changes;
use serde_json::{Value, json};

use crate::names::{connect_to, say};
use crate::page::Browser;
use crate::simulation::{Job, Machine, SimulatedNode, introduce, wait_until};
use crate::taking_back::share;

/// One second for each unit, and only one of them at a time.
const JOB: Job = Job {
    run: r#"["train", "2000"]"#,
    work: "kind = \"map\"\nunits = 2",
    limits: "cpus = 4",
    verify: "",
};

/// A pc with a GPU, which says that it is busy.
fn pc_with_a_gpu() -> Machine {
    Machine { ask_gpu: Some(|_| Ok("97 %, 4096 MiB, 71".into())), ..Machine::named("pc") }
}

/// Asks a machine to describe itself, and returns the text that has come from it.
async fn description_from(asking: &SimulatedNode, other: &SimulatedNode) -> Value {
    let mut conversation = asking.node.talk_to(other.node.id).await.unwrap();
    conversation.say(&Message::DescribeMachine).await.unwrap();
    match conversation.hear_soon().await.unwrap() {
        Message::Description(description) => serde_json::to_value(description).unwrap(),
        other => panic!("{other:?} is no description"),
    }
}

/// What the terminal shows below the name of a machine.
async fn seen_below(name: &str, owner: &SimulatedNode) -> Vec<String> {
    let shown = owner.command(Request::ShowPeers).await.unwrap();
    let below = shown.lines().skip_while(|line| !line.starts_with(name)).skip(1);
    below.map_while(|line| line.strip_prefix("    ")).map(str::to_owned).collect()
}

#[tokio::test]
async fn an_owner_sees_what_a_machine_is_and_how_busy() {
    let laptop = Machine::named("laptop").start().await;
    let pc = pc_with_a_gpu().start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], JOB).await;
    wait_until("a unit to run", || !pc.node.queue.units_of_others().is_empty()).await;

    let [machine, now] = seen_below("pc ", &laptop).await.try_into().unwrap();
    assert_eq!(machine, "a GPU · laptop · lends 4 of 4 CPUs, 16 GB of 16 GB, but not its GPU");
    assert!(now.starts_with("now: GPU 97%, 4 GB free, 71 °C · processor "), "{now}");
    assert!(now.contains("% · ") && now.contains(" of memory free · 1 unit running"), "{now}");
    // Our owner sees the same of this machine as others do.
    let [machine, now] = seen_below("laptop ", &laptop).await.try_into().unwrap();
    assert_eq!(machine, "laptop · lends 4 of 4 CPUs, 16 GB of 16 GB");
    assert!(now.starts_with("now: processor ") && now.ends_with(" 0 units running"), "{now}");
    laptop.wait_for(job.number).await.unwrap();
}

#[tokio::test]
async fn what_an_owner_hides_never_leaves_the_machine() {
    let laptop = Machine::named("laptop").start().await;
    let pc = pc_with_a_gpu().start().await;
    introduce(&laptop, &pc).await;
    let everything = description_from(&laptop, &pc).await["now"].clone();
    let hide = |details: &[Detail]| Changes { hide: details.into(), ..Default::default() };
    let tell = |details: &[Detail]| Changes { tell: details.into(), ..Default::default() };

    let words = [
        (Detail::Processor, &["processor"][..]),
        (Detail::Memory, &["free_memory"]),
        (Detail::Gpu, &["gpu", "free_gpu_memory"]),
        (Detail::Temperature, &["temperature"]),
        (Detail::Units, &["units"]),
    ];
    for (detail, hidden) in words {
        let answer = share(&pc, hide(&[detail])).await;
        assert!(answer.ends_with(&format!("is, except {detail}")), "{answer}");
        let now = description_from(&laptop, &pc).await["now"].clone();
        for (word, _) in everything.as_object().unwrap() {
            assert_eq!(now.get(word).is_none(), hidden.contains(&word.as_str()), "{word}: {now}");
        }
        share(&pc, tell(&[detail])).await;
    }

    let answer = share(&pc, hide(&words.map(|(detail, _)| detail))).await;
    assert!(answer.ends_with("others cannot see how busy this machine is"), "{answer}");
    assert_eq!(description_from(&laptop, &pc).await["now"], json!({}));
    assert_eq!(seen_below("pc ", &laptop).await.len(), 1);
    // Their owner sees no more than the others.
    assert_eq!(seen_below("pc ", &pc).await.len(), 1);
}

#[tokio::test]
async fn a_machine_that_hides_everything_still_gets_work() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let hide = vec![Detail::Processor, Detail::Memory, Detail::Units];
    share(&pc, Changes { hide, ..Default::default() }).await;

    let job = laptop.start_job_on(&["pc"], Job { run: r#"["train", "200"]"#, ..JOB }).await;
    laptop.wait_for(job.number).await.unwrap();
    assert!(laptop.history_with(&pc).received > 0.0, "it earns credit as before");
}

static TIMES_ASKED: AtomicU32 = AtomicU32::new(0);

/// A GPU that nobody uses can save energy, but not if it is asked how it is.
#[tokio::test]
async fn nothing_is_measured_while_nobody_looks() {
    let count = |_: &str| {
        TIMES_ASKED.fetch_add(1, Ordering::Relaxed);
        Ok("0 %, 12288 MiB, 35".into())
    };
    let with_a_gpu = |name| Machine { ask_gpu: Some(count), ..Machine::named(name) };
    let (laptop, pc) = (with_a_gpu("laptop").start().await, with_a_gpu("pc").start().await);
    introduce(&laptop, &pc).await;
    let page = Browser::open(&laptop).await;
    let job = laptop.start_job_on(&["pc"], JOB).await;
    while !job.has_ended() {
        page.status().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(TIMES_ASKED.load(Ordering::Relaxed), 0);

    // One answer serves all those that ask at the same moment.
    tokio::join!(seen_below("pc ", &laptop), seen_below("pc ", &pc), page.ask("/machines"));
    assert_eq!(TIMES_ASKED.load(Ordering::Relaxed), 2, "once for each machine");
}

#[tokio::test]
async fn the_page_asks_the_machines_only_when_it_shows_them() {
    let laptop = Machine::named("laptop").start().await;
    let pc = pc_with_a_gpu().start().await;
    introduce(&laptop, &pc).await;
    let page = Browser::open(&laptop).await;
    let [ours, theirs] = [&laptop, &pc].map(|machine| fingerprint(machine.node.id));
    let machines = page.ask("/machines").await;
    let text = machines[&theirs][1].as_str().unwrap();
    assert!(text.starts_with("now: GPU 97%"), "{machines}");
    assert_eq!(machines[&ours][0], page.ask("/machine").await[0]);
    assert_eq!(machines.as_object().unwrap().len(), 2);

    page.command(json!({"Share": {"hide": ["units"]}})).await.unwrap();
    assert_eq!(page.status().await["lending"]["hidden"], json!(["units"]));
    let ours = page.ask("/machine").await;
    assert!(!ours[1].as_str().unwrap().contains("running"), "{ours}");
}

/// It could not answer, and it would write in its log that it does not understand.
#[tokio::test]
async fn an_older_machine_is_not_asked_what_it_does_not_know() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    say(&connection, br#"{"name": "old pc", "lent_for": null}"#).await;
    let has_heard_us = || laptop.node.name_of(us.id()) == "old pc";
    wait_until("the laptop to hear our name", has_heard_us).await;
    let shown = seen_below("old pc ", &laptop).await;
    assert_eq!(shown, ["it has an older version of Mulo, which says no more: update it"]);
}
