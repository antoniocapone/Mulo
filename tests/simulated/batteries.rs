//! Laptops whose owners unplug them while others are using them.

use std::time::Duration;

use chrono::{Local, TimeDelta};
use mulo::availability::Availability;
use mulo::queue::TIME_TO_PLUG_IN_AGAIN;
use mulo::settings::Changes;

use crate::notices::wait_to_see;
use crate::simulation::{Machine, SimulatedNode, introduce, wait_until};
use crate::steady::on_a_steady_computer;
use crate::taking_back::{LONG_UNITS, share};

/// Unplugs a laptop, as if that had happened earlier: only this much of the time
/// to plug it in again is left.
fn unplug(laptop: &SimulatedNode, time_left: TimeDelta) {
    let time = Local::now() - TIME_TO_PLUG_IN_AGAIN + time_left;
    laptop.node.queue.set_unplugged_at(Some(time));
}

fn plug_in(laptop: &SimulatedNode) {
    laptop.node.queue.set_unplugged_at(None);
}

/// A pc that has sent a job, and a laptop that is running two of its units.
async fn pc_and_busy_laptop() -> (SimulatedNode, SimulatedNode, u32) {
    let pc = Machine::named("pc").start().await;
    let laptop = Machine::named("laptop").start().await;
    introduce(&pc, &laptop).await;
    let job = pc.start_job(LONG_UNITS).number;
    wait_until("the laptop to be busy", || laptop.node.queue.units_of_others().len() == 2).await;
    (pc, laptop, job)
}

#[tokio::test]
async fn units_of_others_stop_if_a_laptop_stays_unplugged() {
    let (pc, laptop, job) = pc_and_busy_laptop().await;
    unplug(&laptop, TimeDelta::milliseconds(300));
    let job = pc.wait_for(job).await.unwrap();
    assert_eq!(job.times_shown("laptop has stopped unit"), 2, "{:?}", job.lines);
    assert!(!job.has_shown("failed"), "{:?}", job.lines);
    assert_eq!(laptop.history_with(&pc).given, 0.0, "that work was for nothing");
}

#[tokio::test]
async fn units_of_others_go_on_if_a_laptop_is_plugged_in_again_soon() {
    on_a_steady_computer(|| async {
        let (pc, laptop, job) = pc_and_busy_laptop().await;
        unplug(&laptop, TimeDelta::seconds(1));
        tokio::time::sleep(Duration::from_millis(300)).await;
        plug_in(&laptop);
        let job = pc.wait_for(job).await.unwrap();
        assert!(!job.has_shown("laptop has stopped"), "{:?}", job.lines);
        assert!(laptop.history_with(&pc).given > 0.0);
    })
    .await;
}

#[tokio::test]
async fn the_owner_can_lend_a_laptop_even_while_it_runs_on_its_battery() {
    let laptop = Machine::named("laptop").start().await;
    let availability = || laptop.node.queue.availability();
    unplug(&laptop, TimeDelta::zero());
    assert_eq!(availability(), Availability::NotNow, "its owner has not said so");

    let on_battery = Changes { on_battery: true, ..Default::default() };
    let shown = share(&laptop, on_battery).await;
    assert!(shown.contains("  battery    others may use this machine even while"), "{shown}");
    assert_eq!(availability(), Availability::Always);

    let only_plugged_in = Changes { only_plugged_in: true, ..Default::default() };
    let shown = share(&laptop, only_plugged_in).await;
    assert!(shown.contains("  battery    in use, so others cannot use this machine"), "{shown}");
    assert_eq!(availability(), Availability::NotNow);
    plug_in(&laptop);
    assert_eq!(availability(), Availability::Always);
}

#[tokio::test]
async fn others_hear_that_a_laptop_was_unplugged() {
    let pc = Machine::named("pc").start().await;
    let laptop = Machine::named("laptop").start().await;
    introduce(&pc, &laptop).await;
    unplug(&laptop, TIME_TO_PLUG_IN_AGAIN);
    wait_to_see(&pc, "  trusted, connected, lent until ").await;
    unplug(&laptop, TimeDelta::zero());
    wait_to_see(&pc, "  trusted, connected, not lent at the moment").await;

    let job = pc.submit(LONG_UNITS).await.unwrap();
    let reason = "not using laptop: it runs on its battery at the moment";
    assert_eq!(job.times_shown(reason), 1, "{:?}", job.lines);
    plug_in(&laptop);
    wait_until("the laptop to be lent again", || {
        pc.node.network.availability_of(laptop.node.id) == Availability::Always
    })
    .await;
}

#[tokio::test]
async fn the_jobs_of_its_owner_go_on_while_a_laptop_runs_on_its_battery() {
    let laptop = Machine::named("laptop").start().await;
    let job = laptop.start_job(LONG_UNITS);
    wait_until("the first unit", || !job.progress.report().lines.is_empty()).await;
    unplug(&laptop, TimeDelta::zero());
    let job = laptop.wait_for(job.number).await.unwrap();
    assert_eq!(job.units_started_on("laptop"), 4, "{:?}", job.lines);
}
