//! Machines that are asleep, and jobs that wake them.

use std::io::ErrorKind;
use std::net::UdpSocket;
use std::time::Duration;

use chrono::{Local, Timelike};
use mulo::commands::Request;
use mulo::net::waking::Waking;
use mulo::quantity::Hours;
use mulo::settings::Changes;
use serde_json::json;

use crate::page::Browser;
use crate::simulation::{Job, Machine, SimulatedNode, has_said, introduce, wait_until};

/// Two minutes, in which nothing happens.
const LONG_JOB: Job = Job {
    run: r#"["train", "240000"]"#,
    work: "kind = \"map\"\nunits = 1",
    limits: "cpus = 4",
    verify: "",
};
/// Twenty seconds.
const SHORT_JOB: Job = Job { run: r#"["train", "40000"]"#, ..LONG_JOB };
/// No time at all.
const UNIT: Job = Job { run: r#"["infer", "9"]"#, ..LONG_JOB };

const CARD: &str = "3c:7c:3f:10:ab:01";
/// Nobody says whether a message has arrived, so it is sent this many times.
const TIMES: usize = 3;

/// Hears what should wake others.
struct Listener(UdpSocket);

impl Listener {
    fn new() -> Listener {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        Listener(socket)
    }

    /// A laptop that speaks to this listener, and to nobody else, to wake others.
    fn laptop(&self) -> Machine {
        Machine { listens: self.0.local_addr().unwrap(), ..Machine::doomed("laptop") }
    }

    /// How many messages have come since the last time. All must be for this card.
    fn messages(&self) -> usize {
        let mut message = [0; 200];
        let mut count = 0;
        loop {
            match self.0.recv(&mut message) {
                Ok(length) => {
                    assert_eq!(
                        (length, &message[96..102]),
                        (102, &[0x3c, 0x7c, 0x3f, 0x10, 0xab, 1][..])
                    );
                    count += 1;
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return count,
                Err(error) => panic!("{error}"),
            }
        }
    }
}

/// A machine with a cable, whose owner lets others wake it.
async fn pc_that_can_be_woken() -> SimulatedNode {
    let pc = Machine { card: Some(CARD), ..Machine::doomed("pc") }.start().await;
    share(&pc, Changes { wake: true, ..Default::default() }).await;
    pc
}

async fn share(node: &SimulatedNode, changes: Changes) -> String {
    node.command(Request::Share(changes)).await.unwrap()
}

/// What this node knows about how to wake the only one that it trusts.
fn waking_known_to(node: &SimulatedNode) -> Option<Waking> {
    node.node.ledger.trusted_nodes().unwrap().pop().unwrap().waking
}

#[tokio::test]
async fn a_job_wakes_the_machine_that_it_was_sent_to() {
    let listener = Listener::new();
    let (laptop, pc) = (listener.laptop().start().await, pc_that_can_be_woken().await);
    introduce(&laptop, &pc).await;
    wait_until("the laptop to know how", || waking_known_to(&laptop).is_some()).await;
    let pc = pc.fall_asleep();
    wait_until("the laptop to notice", || laptop.node.network.connected().is_empty()).await;
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    assert!(shown.ends_with(", a job will wake it if it is asleep"), "{shown}");
    let peer = &Browser::open(&laptop).await.status().await["peers"][0];
    assert_eq!(peer["can_be_woken"], json!(true));

    let job = laptop.start_job_on(&["pc"], UNIT).await;
    wait_until("a message", || listener.messages() > 0).await;
    let _pc = pc.wake_up().await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert!(job.has_shown("waking pc, in case it is asleep"), "{:?}", job.lines);
    assert_eq!(job.units_started_on("pc"), 1);
    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    assert!(!shown.contains("asleep"), "{shown}");
}

/// The clock of this laptop runs as fast as the test needs, but it is alone.
#[tokio::test(start_paused = true)]
async fn only_a_job_that_takes_long_wakes_others_and_only_once() {
    let listener = Listener::new();
    let laptop = listener.laptop().start_alone().await;
    let trust = |hours| {
        let waking = Some(Waking { cards: vec![CARD.parse().unwrap()], hours });
        let id = iroh::SecretKey::from_bytes(&[7; 32]).public();
        laptop.node.ledger.trust(id, "pc", None).unwrap();
        laptop.node.ledger.remember_waking(id, waking.as_ref()).unwrap();
    };
    trust(Hours::Always);
    let short = laptop.submit(SHORT_JOB).await.unwrap();
    assert!(!short.has_shown("waking pc") && listener.messages() == 0, "{:?}", short.lines);
    let long = laptop.submit(LONG_JOB).await.unwrap();
    assert_eq!((long.times_shown("waking pc"), listener.messages()), (1, TIMES));
    // The pc could not do anything for this one.
    let chosen = laptop.start_job_on(&["laptop"], LONG_JOB).await;
    let chosen = laptop.wait_for(chosen.number).await.unwrap();
    assert!(!chosen.has_shown("waking pc") && listener.messages() == 0, "{:?}", chosen.lines);

    let later = Local::now().hour() + 2;
    trust(Hours::Between { from: later % 24, to: (later + 1) % 24 });
    let long = laptop.submit(LONG_JOB).await.unwrap();
    assert!(!long.has_shown("waking pc") && listener.messages() == 0, "{:?}", long.lines);
}

#[tokio::test]
async fn whoever_puts_a_machine_to_sleep_during_a_job_is_not_disturbed_by_it() {
    let listener = Listener::new();
    let (laptop, pc) = (listener.laptop().start().await, pc_that_can_be_woken().await);
    introduce(&laptop, &pc).await;
    wait_until("the laptop to know how", || waking_known_to(&laptop).is_some()).await;
    let job = laptop.start_job_on(&["pc"], LONG_JOB).await;
    wait_until("the first unit", || has_said(&job, "on pc: started")).await;
    let _asleep = pc.fall_asleep();
    wait_until("the laptop to notice", || has_said(&job, "waiting for pc")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!has_said(&job, "waking pc") && listener.messages() == 0);
}

/// It has gone to sleep after the job was sent, but now our owner asks for it.
#[tokio::test]
async fn a_job_wakes_the_machine_that_its_owner_moves_it_to() {
    let listener = Listener::new();
    let (laptop, pc) = (listener.laptop().start().await, pc_that_can_be_woken().await);
    introduce(&laptop, &pc).await;
    wait_until("the laptop to know how", || waking_known_to(&laptop).is_some()).await;
    let [first, second] = [
        laptop.start_job_on(&["laptop"], LONG_JOB).await,
        laptop.start_job_on(&["laptop"], LONG_JOB).await,
    ];
    let is_second = || has_said(&second, &format!("waiting for job {}", first.number));
    wait_until("the second to wait", is_second).await;
    let _asleep = pc.fall_asleep();
    wait_until("the laptop to notice", || laptop.node.network.connected().is_empty()).await;

    let request = Request::Move { job: second.number, on: vec!["pc".into()], start_again: false };
    laptop.command(request).await.unwrap();
    wait_until("a message", || listener.messages() > 0).await;
    assert!(has_said(&second, "waking pc, in case it is asleep"));
}

#[tokio::test]
async fn a_machine_is_woken_only_if_its_owner_wants_it() {
    let (laptop, pc) = (
        Machine::named("laptop").start().await,
        Machine { card: Some(CARD), ..Machine::named("pc") },
    );
    let pc = pc.start().await;
    introduce(&laptop, &pc).await;
    assert!(!share(&pc, Changes::default()).await.contains("asleep"));
    assert_eq!(waking_known_to(&laptop), None);

    let shown = share(&pc, Changes { wake: true, ..Default::default() }).await;
    assert!(shown.contains("asleep     others wake this machine when they have a job"), "{shown}");
    wait_until("the laptop to know how", || waking_known_to(&laptop).is_some()).await;
    let lending = &Browser::open(&pc).await.status().await["lending"];
    assert_eq!((&lending["has_cable"], &lending["wakes"]), (&json!(true), &json!(true)));

    let hours = |text: &str| Changes { hours: text.parse().ok(), ..Default::default() };
    let is_known =
        |text: &str| waking_known_to(&laptop).is_some_and(|it| it.hours.to_string() == text);
    share(&pc, hours("22-8")).await;
    wait_until("the laptop to know when", || is_known("22-8")).await;
    let stop = Changes { stop_in: "0s".parse().ok(), ..hours("always") };
    let no_longer = Changes { no_wake: true, ..Default::default() };
    for (changes, again) in [(hours("never"), true), (stop, true), (no_longer, false)] {
        share(&pc, changes).await;
        wait_until("the laptop to forget", || waking_known_to(&laptop).is_none()).await;
        share(&pc, hours("always")).await;
        if again {
            wait_until("the laptop to know how", || is_known("always")).await;
        }
    }
    assert_eq!(waking_known_to(&laptop), None);
}

#[tokio::test]
async fn an_owner_hears_what_keeps_others_from_waking_the_machine() {
    let wake = || Changes { wake: true, ..Default::default() };
    let laptop = Machine::named("laptop").start().await;
    let shown = share(&laptop, wake()).await;
    assert!(shown.contains("only through a network cable, and it has none"), "{shown}");

    let pc = Machine { card: Some(CARD), ..Machine::named("pc") }.start().await;
    std::fs::write(pc.node.folder.join("cards/eth0/device/power/wakeup"), "disabled").unwrap();
    let shown = share(&pc, wake()).await;
    assert!(shown.contains("its network card, eth0, is not set up for it"), "{shown}");
}
