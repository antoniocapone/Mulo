//! Machines whose disk breaks. Their nodes come back from a backup, on a new
//! computer.

use mulo::backup;
use mulo::commands::Request;

use crate::credits::SMALL;
use crate::simulation::{Machine, introduce, wait_until};

/// The laptop does nothing about it. It has not even been told.
#[tokio::test]
async fn a_new_computer_takes_the_place_of_one_that_is_gone() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], SMALL).await;
    laptop.wait_for(job.number).await.unwrap();
    let earned = laptop.history_with(&pc).received;
    assert!(earned > 0.0);

    // The node is running, as it would for an owner who does this now and then.
    let (id, copy) = (pc.node.id, tempfile::tempdir().unwrap());
    let copy = copy.path().join("pc.tar");
    backup::save(&pc.node.folder, &copy).unwrap();
    pc.pull_the_plug();
    let pc = Machine { cpus: 2, ..Machine::named("a new computer") }.start_from(&copy).await;
    assert_eq!((pc.node.id, pc.node.name()), (id, "pc".to_owned()));

    introduce(&laptop, &pc).await;
    let job = laptop.start_job_on(&["pc"], SMALL).await;
    laptop.wait_for(job.number).await.unwrap();
    assert_eq!(laptop.history_with(&pc).received, 2.0 * earned, "it goes on from there");
}

/// The laptop has read receipts that the backup does not have.
#[tokio::test]
async fn whoever_comes_back_from_an_old_backup_is_believed() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    let tablet = Machine::named("tablet").start().await;
    introduce(&laptop, &tablet).await;
    introduce(&laptop, &pc).await;
    let owed = || laptop.node.ledger.debts().unwrap().of_friends_to(tablet.node.id);
    let hear = async |credits| wait_until("the news", || owed() == credits).await;
    pc.node.ledger.record_received(tablet.node.id, 100.0).unwrap();
    let copy = tempfile::tempdir().unwrap();
    let copy = copy.path().join("pc.tar");
    backup::save(&pc.node.folder, &copy).unwrap();
    pc.node.ledger.record_received(tablet.node.id, 100.0).unwrap();
    hear(200.0).await;

    pc.pull_the_plug();
    let pc = Machine::named("a new computer").start_from(&copy).await;
    introduce(&laptop, &pc).await;
    pc.node.ledger.record_received(tablet.node.id, 50.0).unwrap();
    hear(250.0).await;
    let shown = laptop.command(Request::ShowCredits).await.unwrap();
    assert!(!shown.contains("make no sense"), "{shown}");
}
