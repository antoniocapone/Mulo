//! What machines tell each other about the work that others did for them.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::Connection;
use mulo::commands::Request;
use mulo::net::fingerprint;
use mulo::net::protocol::{Conversation, Message};
use mulo::receipt::Chain;
use tokio::time::timeout;

use crate::credits::{SMALL, compete};
use crate::names::{connect_again, connect_to};
use crate::simulation::{Machine, SimulatedNode, introduce, wait_until};
use crate::steady::on_a_steady_computer;

/// What the friends of a machine owe to another one, as far as it knows.
fn owed_by_friends_of(machine: &SimulatedNode, worker: &SimulatedNode) -> f64 {
    machine.node.ledger.debts().unwrap().of_friends_to(worker.node.id)
}

async fn show_credits(machine: &SimulatedNode) -> String {
    machine.command(Request::ShowCredits).await.unwrap()
}

/// A friend works for a large machine, and a helper just as much for the friend.
/// Returns the large machine, and then the friend, the helper and a newcomer.
pub async fn friend_helper_and_newcomer() -> (SimulatedNode, [SimulatedNode; 3]) {
    let small = |name| Machine { cpus: 1, speed: 20_000.0, ..Machine::named(name) }.start();
    let [friend, helper, new] = [small("friend").await, small("helper").await, small("new").await];
    let large = Machine::named("large").start().await;
    for (requester, worker, name) in [(&friend, &helper, "helper"), (&large, &friend, "friend")] {
        introduce(requester, worker).await;
        let job = requester.start_job_on(&[name], SMALL).await;
        requester.wait_for(job.number).await.unwrap();
    }
    introduce(&large, &helper).await;
    introduce(&large, &new).await;
    wait_until("the news", || owed_by_friends_of(&large, &helper) > 0.0).await;
    (large, [friend, helper, new])
}

#[tokio::test]
async fn whoever_worked_for_a_friend_gets_more_than_a_newcomer() {
    on_a_steady_computer(|| async {
        let (large, others) = friend_helper_and_newcomer().await;
        let shown = show_credits(&large).await;
        let expected = "
friend                      14400            0            0            0     62%
helper                          0            0            0        14400     33%
new                             0            0            0            0      4%
";
        assert!(shown.contains(expected), "{shown}");

        compete(&others, Duration::from_secs(1)).await;
        let [friend, helper, new] = others.each_ref().map(|other| large.history_with(other).given);
        let all = format!("the friend got {friend}, the helper {helper}, and the newcomer {new}");
        assert!(friend > 1.3 * helper && helper > 3.0 * new && new > 0.0, "{all}");
    })
    .await;
}

#[tokio::test]
async fn a_machine_hears_of_the_work_between_its_friends_even_if_it_was_away() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    let tablet = Machine::named("tablet").start().await;
    let work = |credits| pc.node.ledger.record_received(tablet.node.id, credits).unwrap();
    // These receipts do not fit into one message.
    (0..250).for_each(|_| work(1.0));
    introduce(&laptop, &tablet).await;
    introduce(&laptop, &pc).await;
    let hear = async |laptop: &SimulatedNode, credits| {
        wait_until("the news", || owed_by_friends_of(laptop, &tablet) == credits).await;
    };
    hear(&laptop, 250.0).await;
    work(50.0);
    hear(&laptop, 300.0).await;

    let laptop = laptop.crash_and_start_again().await;
    work(20.0);
    assert_eq!(owed_by_friends_of(&laptop, &tablet), 300.0);
    introduce(&laptop, &pc).await;
    hear(&laptop, 320.0).await;
    assert_eq!(laptop.node.ledger.doubt_about(pc.node.id).unwrap(), None);
}

#[tokio::test]
async fn an_older_copy_of_the_receipts_is_noticed_and_the_owner_can_start_again() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    let tablet = Machine::named("tablet").start().await;
    introduce(&laptop, &tablet).await;
    introduce(&laptop, &pc).await;
    let [ledger, copy] = ["ledger.sqlite", "copy"].map(|name| pc.node.folder.join(name));
    pc.node.ledger.record_received(tablet.node.id, 100.0).unwrap();
    fs::copy(&ledger, &copy).unwrap();
    pc.node.ledger.record_received(tablet.node.id, 100.0).unwrap();
    let hear = async |credits| {
        wait_until("the news", || owed_by_friends_of(&laptop, &tablet) == credits).await;
    };
    hear(200.0).await;

    fs::rename(&copy, &ledger).unwrap();
    let pc = pc.crash_and_start_again().await;
    introduce(&laptop, &pc).await;
    hear(0.0).await;
    let shown = show_credits(&laptop).await;
    let doubt = "The receipts of pc make no sense: there are fewer than before.";
    let advice = format!("run \"mulo distrust {}\"", fingerprint(pc.node.id));
    assert!(shown.contains(doubt) && shown.contains(&advice), "{shown}");

    laptop.distrust(&pc);
    wait_until("the pc to be cut off", || !pc.is_connected_to(&laptop)).await;
    introduce(&laptop, &pc).await;
    hear(100.0).await;
    assert!(!show_credits(&laptop).await.contains("make no sense"));
}

/// Waits until a machine asks for our receipts, as it does with every node.
async fn wait_to_show_receipts(connection: &Connection) -> Conversation {
    let listen = async {
        let (to, from) = connection.accept_bi().await.unwrap();
        let mut conversation = Conversation::new(from, to, Arc::default());
        let question = conversation.hear().await.unwrap();
        assert!(matches!(question, Message::ShowReceipts { after: 0 }), "{question:?}");
        conversation
    };
    timeout(Duration::from_secs(10), listen).await.expect("nobody asks for our receipts")
}

/// Two machines that call each other at the same moment have two connections,
/// and ask for receipts on both.
#[tokio::test]
async fn receipts_that_arrive_twice_count_once_and_look_honest() {
    let laptop = Machine::named("laptop").start().await;
    let (us, first) = connect_to(&laptop).await;
    let second = connect_again(&us, &laptop).await;
    let mut first = wait_to_show_receipts(&first).await;
    let mut second = wait_to_show_receipts(&second).await;
    let has_read = |credits| {
        let signed = || laptop.node.ledger.signed_for_by(us.id()).unwrap();
        wait_until("the receipts to be read", move || signed() == credits)
    };
    let mut chain = Chain::default();
    let mut sign = |credits| chain.sign_next(us.secret_key(), laptop.node.id, credits).unwrap();

    let receipt = sign(100.0);
    first.say(&Message::Receipts(vec![receipt.clone()])).await.unwrap();
    has_read(100.0).await;
    // This left before there was anything to show, but arrives later.
    second.say(&Message::Receipts(Vec::new())).await.unwrap();
    second.say(&Message::Receipts(vec![receipt, sign(50.0)])).await.unwrap();
    has_read(150.0).await;
    assert_eq!(laptop.node.ledger.doubt_about(us.id()).unwrap(), None);
}
