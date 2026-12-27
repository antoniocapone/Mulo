//! Machines whose disk breaks. Their nodes come back from a backup, on a new
//! computer.

use std::fs;

use mulo::backup;
use mulo::commands::Request;
use mulo::ledger::Ledger;
use mulo::node::read_or_create_key;

use crate::credits::SMALL;
use crate::damage::Damage;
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

#[tokio::test]
async fn a_damaged_backup_brings_back_the_same_node_or_none_at_all() {
    let pc = Machine::named("pc").start_alone().await;
    let tablet = Machine::named("tablet").start_alone().await;
    pc.trust(&tablet);
    pc.node.ledger.record_received(tablet.node.id, 100.0).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let copy = folder.path().join("pc.tar");
    backup::save(&pc.node.folder, &copy).unwrap();
    // The ledger takes most of it. But the rest matters just as much.
    let good = fs::read(&copy).unwrap();
    let (start, ledger) = good.split_at(4096);

    let mut times_restored = 0;
    for case in 0..500 {
        let (mut damage, mut parts) = (Damage::new(case), [start.to_vec(), ledger.to_vec()]);
        damage.spoil_bytes(&mut parts[case as usize % 2]);
        fs::write(&copy, parts.concat()).unwrap();
        let place = tempfile::tempdir().unwrap();
        let Ok(restored) = backup::restore(&copy, place.path()) else {
            assert!(!place.path().join("identity.key").exists(), "case {case}");
            continue;
        };
        times_restored += 1;
        assert_eq!((restored.id, restored.name.as_str()), (pc.node.id, "pc"), "case {case}");
        let key = read_or_create_key(place.path()).unwrap();
        let ledger = Ledger::open(&place.path().join("ledger.sqlite"), key).unwrap();
        assert_eq!(ledger.trusted_nodes().unwrap(), pc.node.ledger.trusted_nodes().unwrap());
        assert_eq!(ledger.history(tablet.node.id).unwrap(), pc.history_with(&tablet));
    }
    // Some damages change nothing that matters, such as the time of a file.
    assert!((1..250).contains(&times_restored), "{times_restored} times");
}
