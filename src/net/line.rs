//! Tests how fast the lines to other machines are, when our owner wants to know.
//!
//! Two machines send each other bytes that mean nothing, first in one direction
//! and then in the other. Whoever receives them asks for them and measures:
//! whoever sends them would also count those that only fill the buffers along
//! the way. While the files of jobs are travelling, there is no test.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::NodeId;
use super::protocol::{Conversation, Message, instead_of_an_answer};
use super::speed::{Line, Meter};
use crate::availability::Availability;
use crate::node::Node;

/// The first measure is only there to know how much to ask for. The others may
/// ask for four times as much each time.
const FIRST_BYTES: u64 = 64 << 10;
const MOST_BYTES: u64 = 1 << 30;
/// How long a measure should take, and how long it has to take to count.
const GOOD_MEASURE: Duration = Duration::from_millis(500);
const SHORTEST_MEASURE: Duration = Duration::from_millis(200);
/// The speed is steady when two measures in a row differ by less than this.
const SMALL_DIFFERENCE: f64 = 0.1;
/// If it never is, the test of one direction ends after so long.
const TIME_TO_BE_STEADY: Duration = Duration::from_secs(3);
/// If the line stalls, the whole test does.
const LONGEST_TEST: Duration = Duration::from_secs(10);
/// The other machine may first have to wait as long as its last test has taken.
const PATIENCE: Duration = Duration::from_secs(25);
/// How often to look whether the files of a job have begun to travel.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_millis(100);
/// Any single answer may be late, because the machine was doing something else.
const ANSWERS: usize = 10;

/// What our owner sees of the line to one machine.
#[derive(Debug, Serialize)]
pub struct TestedLine {
    pub name: String,
    /// How fast bytes travel to it and from it, such as `94 MB/s`, if we know.
    pub sending: Option<String>,
    pub receiving: Option<String>,
    /// How soon it answers, such as `1 ms`.
    pub answers_in: Option<String>,
    /// Why there was no test, if so.
    pub trouble: Option<String>,
}

/// Tests the lines to these machines, one after the other, because all of them
/// share ours. The fastest comes first.
pub async fn test_all(node: &Node, machines: BTreeSet<NodeId>) -> Vec<TestedLine> {
    let _alone = node.network.tests.lock().await;
    let mut tested = Vec::new();
    for machine in machines {
        let result = test_one(node, machine).await;
        let traffic = node.network.traffic_with(machine);
        let is_there = node.network.connected().contains(&machine);
        let speed = |meter: &Meter| meter.speed().filter(|_| is_there);
        let line = TestedLine {
            name: node.name_of(machine),
            sending: speed(&traffic.sending),
            receiving: speed(&traffic.receiving),
            answers_in: result.as_ref().ok().map(|time| in_words(*time)),
            trouble: result.err().map(|error| format!("{error:#}")),
        };
        tested.push((traffic.line().time_there_and_back(), line));
    }
    tested.sort_by(|(one, _), (other, _)| one.total_cmp(other));
    tested.into_iter().map(|(_, line)| line).collect()
}

/// Tests the line to one machine and remembers it. Returns how soon the machine
/// answers.
async fn test_one(node: &Node, machine: NodeId) -> Result<Duration> {
    ensure!(machine != node.id, "there is no line to this machine itself");
    ensure!(node.network.connected().contains(&machine), "it cannot be reached now");
    let test = async {
        ensure!(
            node.network.knows_our_questions(machine).await,
            "it has an older version of Mulo, which cannot test lines: update it"
        );
        test(&mut node.network.talk_to(machine).await?).await
    };
    let (line, answers_in) = tokio::select! {
        biased;
        () = wait_for_real_files(node) => {
            bail!("no test, because it would slow down the files of a job")
        }
        tested = timeout(PATIENCE, test) => tested.context("it does not answer")??,
    };
    node.network.traffic_with(machine).learn(line);
    node.remember_line(machine);
    Ok(answers_in)
}

/// Tests the line to whoever is on the other side. Also returns how soon it
/// answers.
pub async fn test(conversation: &mut Conversation) -> Result<(Line, Duration)> {
    conversation.say(&Message::TestLine).await?;
    match conversation.hear().await? {
        Message::Ready => {}
        other => return Err(instead_of_an_answer(other)),
    }
    let answers_in = time_to_answer(conversation).await?;
    let receiving = Some(measure(conversation).await?);
    let sending = Some(let_it_measure(conversation).await?);
    Ok((Line { sending, receiving }, answers_in))
}

/// Takes part in a test that another machine wants, unless there is something
/// more important to do.
pub async fn serve(node: &Node, other: NodeId, mut conversation: Conversation) -> Result<()> {
    let refuse = |reason: &str| Message::Refuse { reason: reason.into() };
    if node.queue.availability() == Availability::NotNow {
        return conversation.say(&refuse("it is not lent at the moment")).await;
    }
    let Ok(mut free_from) = node.network.tests.try_lock() else {
        let reason = "it is testing another line: try again in a few seconds";
        return conversation.say(&refuse(reason)).await;
    };
    sleep_until(*free_from).await;
    let start = Instant::now();
    let result = tokio::select! {
        biased;
        () = wait_for_real_files(node) => {
            conversation.say(&refuse("the files of a job are travelling there")).await
        }
        tested = timeout(LONGEST_TEST, take_part(&mut conversation)) => {
            tested.context("the test takes too long").flatten().map(|line| {
                node.network.traffic_with(other).learn(line);
                node.remember_line(other);
            })
        }
    };
    // So those who test it again and again leave it free for half of the time.
    *free_from = Instant::now() + start.elapsed();
    result
}

async fn take_part(conversation: &mut Conversation) -> Result<Line> {
    conversation.say(&Message::Ready).await?;
    let sending = Some(let_it_measure(conversation).await?);
    let receiving = Some(measure(conversation).await?);
    Ok(Line { sending, receiving })
}

/// Returns once the files of a job are travelling between us and anyone.
async fn wait_for_real_files(node: &Node) {
    while !node.network.files_are_travelling() {
        sleep(TIME_BETWEEN_LOOKS).await;
    }
}

async fn time_to_answer(conversation: &mut Conversation) -> Result<Duration> {
    let mut soonest = Duration::MAX;
    for _ in 0..ANSWERS {
        let start = Instant::now();
        conversation.fetch_nothing(1).await?;
        soonest = soonest.min(start.elapsed());
    }
    Ok(soonest)
}

/// Asks the other side for bytes until they arrive at a steady speed. Tells it
/// how many arrive in a second, and returns the same.
async fn measure(conversation: &mut Conversation) -> Result<u64> {
    let (start, mut size, mut speeds) = (Instant::now(), FIRST_BYTES, Vec::new());
    let last = loop {
        let time = conversation.fetch_nothing(size).await?;
        let speed = size as f64 / time.as_secs_f64();
        if time >= SHORTEST_MEASURE {
            speeds.push(speed);
        }
        let is_close = |before: f64| (speed - before).abs() < SMALL_DIFFERENCE * before;
        let is_steady = matches!(speeds[..], [.., before, _] if is_close(before));
        if is_steady || start.elapsed() >= TIME_TO_BE_STEADY {
            break speed;
        }
        let enough = speed * GOOD_MEASURE.as_secs_f64();
        size = (enough as u64).min(4 * size).clamp(FIRST_BYTES, MOST_BYTES);
    };
    // Of a speed that goes up and down, the one in the middle says the most.
    speeds.sort_by(f64::total_cmp);
    let speed = speeds.get(speeds.len() / 2).copied().unwrap_or(last) as u64;
    conversation.say(&Message::Measured { speed }).await?;
    Ok(speed)
}

/// Sends the other side as many bytes as it asks for, until it says how many of
/// them arrive in a second.
async fn let_it_measure(conversation: &mut Conversation) -> Result<u64> {
    loop {
        match conversation.hear_soon().await? {
            Message::SendBytes(size @ 1..=MOST_BYTES) => conversation.send_nothing(size).await?,
            Message::Measured { speed } => return Ok(speed),
            other => return Err(instead_of_an_answer(other)),
        }
    }
}

/// Such as `0.4 ms`, or `15 ms`.
fn in_words(time: Duration) -> String {
    let milliseconds = (time.as_secs_f64() * 1000.0).max(0.1);
    let is_short = milliseconds < 9.95;
    let rounded =
        if is_short { (milliseconds * 10.0).round() / 10.0 } else { milliseconds.round() };
    format!("{rounded} ms")
}

#[cfg(test)]
mod tests {
    use super::*;

    const KILOBYTE: u64 = 1 << 10;
    const MEGABYTE: u64 = 1 << 20;

    /// Measures a line whose speed changes at every measure, in this order and then
    /// again from the beginning. Also returns how long this takes.
    async fn measure_a_line(speeds: &[u64]) -> (u64, Duration) {
        let (mut ours, mut theirs) = Conversation::within_this_node();
        let carry = async {
            for speed in speeds.iter().cycle() {
                let Message::SendBytes(size) = theirs.hear().await.unwrap() else { return };
                theirs.send_nothing(1).await.unwrap();
                sleep(Duration::from_secs_f64(size as f64 / *speed as f64)).await;
                theirs.send_nothing(size - 1).await.unwrap();
            }
        };
        let start = Instant::now();
        let (speed, ()) = tokio::join!(measure(&mut ours), carry);
        (speed.unwrap(), start.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn a_test_ends_as_soon_as_the_speed_is_steady() {
        for (speed, seconds) in [(50 * KILOBYTE, 3), (MEGABYTE, 2), (100 * MEGABYTE, 2)] {
            let (measured, time) = measure_a_line(&[speed]).await;
            assert!(measured.abs_diff(speed) < speed / 50, "{measured} instead of {speed}");
            assert!(time < Duration::from_secs(seconds), "{speed}: {time:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_that_is_never_steady_is_measured_all_the_same() {
        let (speed, time) = measure_a_line(&[10 * MEGABYTE, 20 * MEGABYTE]).await;
        assert!((9 * MEGABYTE..21 * MEGABYTE).contains(&speed), "{speed}");
        assert!((3..5).contains(&time.as_secs()), "{time:?}");
    }

    /// Some lines let the first bytes through at once, and only then slow down.
    #[tokio::test(start_paused = true)]
    async fn a_line_that_begins_too_fast_is_not_asked_for_too_much() {
        let speeds = [&[1000 * MEGABYTE; 3][..], &[MEGABYTE; 20]].concat();
        let (speed, time) = measure_a_line(&speeds).await;
        assert!(speed.abs_diff(MEGABYTE) < MEGABYTE / 50, "{speed}");
        assert!(time < Duration::from_secs(6), "{time:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_can_ask_for_more_bytes_than_a_test_needs() {
        for size in [0, MOST_BYTES + 1, u64::MAX] {
            let (mut ours, mut theirs) = Conversation::within_this_node();
            theirs.say(&Message::SendBytes(size)).await.unwrap();
            let start = Instant::now();
            let sent = timeout(LONGEST_TEST, let_it_measure(&mut ours)).await;
            assert!(matches!(sent, Ok(Err(_))) && start.elapsed().is_zero(), "{size}: {sent:?}");
        }
    }

    #[test]
    fn short_times_are_written_with_more_precision() {
        let times = [(0.02, "0.1 ms"), (0.42, "0.4 ms"), (1.0, "1 ms"), (15.2, "15 ms")];
        for (milliseconds, text) in times {
            assert_eq!(in_words(Duration::from_secs_f64(milliseconds / 1000.0)), text);
        }
    }
}
