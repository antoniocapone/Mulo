//! What machines call each other, and how names change.

use std::thread;
use std::time::Duration;

use iroh::endpoint::{Connection, presets};
use iroh::{Endpoint, EndpointAddr, TransportAddr};
use mulo::commands::Request;
use mulo::ledger::TrustedNode;
use mulo::net::{PROTOCOL, fingerprint};
use mulo::settings::Changes;
use serde_json::json;

use crate::simulation::{Job, Machine, SimulatedNode, introduce, wait_until};
use crate::taking_back::take_back;

const JOB: Job =
    Job { run: r#"["infer"]"#, work: "kind = \"map\"\nunits = 2", limits: "", verify: "" };

async fn rename(machine: &SimulatedNode, name: &str) -> Result<String, String> {
    machine.command(Request::Rename { name: name.into() }).await
}

#[tokio::test]
async fn a_new_name_reaches_at_once_those_that_are_connected() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;

    let answer = rename(&pc, " office pc ").await.unwrap();
    assert_eq!(answer, "Others see this machine as \"office pc\" from now on.");
    wait_until("the laptop to hear it", || laptop.calls(&pc) == "office pc").await;
    // Whoever has opened the connection, names go both ways.
    rename(&laptop, "old laptop").await.unwrap();
    wait_until("the pc to hear it", || pc.calls(&laptop) == "old laptop").await;

    let shown = laptop.command(Request::ShowPeers).await.unwrap();
    assert!(shown.starts_with("old laptop ") && shown.contains("\noffice pc "), "{shown}");
    let job = laptop.start_job_on(&["office pc"], JOB).await;
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("office pc"), 2);

    assert!(rename(&pc, " ").await.unwrap_err().contains("write a name that others can read"));
    assert_eq!(pc.node.name(), "office pc");
}

#[tokio::test]
async fn whoever_was_away_hears_the_new_name_later() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    pc.distrust(&laptop);
    wait_until("the laptop to be cut off", || !laptop.is_connected_to(&pc)).await;

    rename(&pc, "office pc").await.unwrap();
    assert_eq!(laptop.calls(&pc), "pc");
    pc.trust(&laptop);
    wait_until("the laptop to hear it", || laptop.calls(&pc) == "office pc").await;
}

#[tokio::test]
async fn a_new_name_survives_a_crash_on_both_sides() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    rename(&pc, "office pc").await.unwrap();
    wait_until("the laptop to hear it", || laptop.calls(&pc) == "office pc").await;

    let pc = pc.crash_and_start_again().await;
    assert_eq!(pc.node.name(), "office pc");
    pc.node.network.close().await;
    let laptop = laptop.crash_and_start_again().await;
    assert_eq!(laptop.calls(&pc), "office pc");
}

/// Connects to a machine that trusts us, without being a node.
pub async fn connect_to(machine: &SimulatedNode) -> (Endpoint, Connection) {
    let us = Endpoint::builder(presets::Minimal).bind().await.unwrap();
    let friend = TrustedNode { id: us.id(), name: "friend".into(), address: None, waking: None };
    machine.node.ledger.trust(&friend).unwrap();
    let connection = connect_again(&us, machine).await;
    (us, connection)
}

/// The same, for someone that it trusts already.
pub async fn connect_again(us: &Endpoint, machine: &SimulatedNode) -> Connection {
    let address = TransportAddr::Ip(([127, 0, 0, 1], machine.node.network.port()).into());
    let address = EndpointAddr::from_parts(machine.node.id, [address]);
    us.connect(address, PROTOCOL).await.unwrap()
}

/// Says something on a stream that goes one way, as machines do to introduce
/// themselves.
pub async fn say(connection: &Connection, text: &[u8]) {
    let mut stream = connection.open_uni().await.unwrap();
    // If it is too long, nobody listens to the end.
    let _ = stream.write_all(text).await;
    let _ = stream.finish();
}

/// The next thing that a machine says on a stream that goes one way.
pub async fn hear(connection: &Connection) -> String {
    let listen = async {
        let mut stream = connection.accept_uni().await.unwrap();
        String::from_utf8(stream.read_to_end(100).await.unwrap()).unwrap()
    };
    tokio::time::timeout(Duration::from_secs(10), listen).await.expect("it says nothing")
}

#[tokio::test]
async fn a_machine_says_welcome_and_then_introduces_itself() {
    let laptop = Machine::named("laptop").start().await;
    let (_us, connection) = connect_to(&laptop).await;
    assert_eq!(hear(&connection).await, "welcome");
    assert_eq!(hear(&connection).await, r#"{"name":"laptop","lent_for":null}"#);
    rename(&laptop, "old laptop").await.unwrap();
    assert_eq!(hear(&connection).await, r#"{"name":"old laptop","lent_for":null}"#);
    take_back(&laptop, "0s").await;
    assert_eq!(hear(&connection).await, r#"{"name":"old laptop","lent_for":"0s"}"#);
}

#[tokio::test]
async fn a_strange_name_does_no_harm() {
    let laptop = Machine::named("laptop").start().await;
    let (us, connection) = connect_to(&laptop).await;
    let names = [
        ("\x1b[2Jpc\r\n", "pc"),
        (&"x".repeat(100), &"x".repeat(40)),
        (&"\u{1f434}".repeat(40), &"\u{1f434}".repeat(40)),
        (" \t ", &fingerprint(us.id())),
        ("pc", "pc"),
    ];
    for (name, expected) in names {
        let nonsense: [&[u8]; 4] = [b"", b"pc", b"{\"name\": \"\xff\"}", &[b'y'; 1 << 20]];
        for text in nonsense {
            say(&connection, text).await;
        }
        say(&connection, json!({"name": name}).to_string().as_bytes()).await;
        let is_known = || laptop.node.name_of(us.id()) == expected;
        wait_until("the name to be known", is_known).await;
    }
}

/// Otherwise one of the two changes could undo the other.
#[tokio::test]
async fn a_machine_can_change_its_name_and_what_it_lends_at_the_same_time() {
    let laptop = Machine::named("laptop").start().await;
    let node = laptop.node.clone();
    let renaming = thread::spawn(move || {
        for number in 1..=200 {
            node.rename(&format!("laptop {number}")).unwrap();
        }
    });
    for number in 1..=200 {
        let cpus = 1 + number % 4;
        laptop.node.share(&Changes { cpus: Some(cpus), ..Default::default() }).unwrap();
        let written = laptop.node.share(&Changes::default()).unwrap();
        assert_eq!(written.cpus, cpus);
    }
    renaming.join().unwrap();
    assert_eq!(laptop.node.share(&Changes::default()).unwrap().name, "laptop 200");
}
