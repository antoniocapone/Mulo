//! Follows what a script of a job prints, for whoever runs `mulo watch`.
//!
//! When a round ends, the next one writes on the same screen. So this goes on until the
//! whole job ends.

use anyhow::{Context, Result, bail};
use tokio::sync::mpsc;

use crate::log;
use crate::node::Node;
use crate::progress::End;
use crate::screen::{Update, note};
use crate::terminal::Tab;

/// Passes on what one of the screens of a job shows, until the job ends. If our owner does
/// not say which one, it is that of a unit that is running.
pub async fn watch(
    node: &Node,
    job: u32,
    screen: Option<usize>,
    listener: &mpsc::Sender<Update>,
) -> Result<()> {
    let job = node.jobs.find(job)?;
    let number = job.number;
    let say = async |text: String| {
        let update = Update { lines: vec![note(&text)], ..Default::default() };
        listener.send(update).await.context("nobody is watching")
    };

    if job.terminal.tabs().is_empty() && !job.has_ended() {
        say(format!("no script of job {number} is running yet")).await?;
    }
    tokio::select! {
        biased;
        () = job.terminal.wait_for_a_screen() => {}
        _ = job.progress.wait_for_the_end() => bail!(
            "no script of job {number} has run since this node started. All that it has said is \
             in {}",
            log::place(&job.results).display()
        ),
    }
    let tabs = job.terminal.tabs();
    let chosen = screen.unwrap_or_else(|| first_running(&tabs));
    let mut reader = job.terminal.find(chosen)?.screen.read();
    if tabs.len() > 1 {
        say(describe_all(node, &tabs, chosen)).await?;
    }

    let end = loop {
        tokio::select! {
            update = reader.next() => listener.send(update).await?,
            end = job.progress.wait_for_the_end() => break end,
        }
    };
    if let Some(update) = reader.rest() {
        listener.send(update).await?;
    }
    say(match end {
        End::Done => format!("job {number} is done"),
        End::Failed(_) => format!("job {number} has failed"),
        End::Cancelled => format!("job {number} was cancelled"),
        End::Interrupted => format!("job {number} goes on when the node starts again"),
    })
    .await
}

/// The number of the first screen where a unit is running, or of the first one.
fn first_running(tabs: &[Tab]) -> usize {
    tabs.iter().position(|tab| tab.is_running).unwrap_or(0) + 1
}

/// Says which screens there are, and who writes on each.
fn describe_all(node: &Node, tabs: &[Tab], chosen: usize) -> String {
    let describe = |(tab, number): (&Tab, usize)| {
        format!("{number} is unit {} on {}", tab.unit, node.name_of(tab.worker))
    };
    let all: Vec<String> = tabs.iter().zip(1..).map(describe).collect();
    format!("this is screen {chosen}. Choose another one with --screen: {}", all.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::round::tests::someone;
    use crate::screen::Screen;

    #[test]
    fn whoever_does_not_choose_a_screen_sees_a_unit_that_is_running() {
        let tab = |is_running| {
            let screen = Screen::default();
            Tab { screen, unit: 0, worker: someone(1), is_running }
        };
        assert_eq!(first_running(&[tab(false), tab(true), tab(true)]), 2);
        assert_eq!(first_running(&[tab(false), tab(false)]), 1);
    }
}
