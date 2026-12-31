//! Runs a command of our owner when a job ends, for example to get a message on a phone.
//!
//! Mulo itself never contacts anyone outside. The command does, and it runs outside the
//! containers, with all that our owner may do. So only a terminal can choose it, and not
//! the page: whoever got into that could otherwise do anything with this computer. The
//! guide for owners is `docs/notify.md`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, sink};
use tokio::process::Command;
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;
use tracing::warn;

use crate::best::BestRound;
use crate::errands::Errand;
use crate::jobs::Job;
use crate::node::Node;
use crate::progress::End;
use crate::text::{printable, printable_lines};

/// Long enough to send a message even if the network is slow.
const LONGEST_RUN: Duration = Duration::from_secs(60);
/// Some programs need a moment to stop when they are asked to.
const TIME_TO_STOP: Duration = Duration::from_secs(5);
/// How much is kept of what the command prints, in bytes.
const LONGEST_ANSWER: u64 = 10_000;
/// Few services accept longer messages, and Linux does not start a program with too long
/// a variable.
const LONGEST_REASON: usize = 1000;
/// What `timeout` says when it had to stop a command: that it did, or that it had to use
/// force.
const STOPPED: [i32; 2] = [124, 137];

/// What our owner has chosen, as it is in the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnCommand {
    /// For the shell.
    pub command: String,
    /// Whether it also runs for a training of someone else that this machine has done
    /// alone.
    #[serde(default)]
    pub for_others_too: bool,
}

/// What our owner can ask about it.
#[derive(Debug, Serialize, Deserialize)]
pub enum Wish {
    Show,
    Choose(OwnCommand),
    /// Run it now, for a job that does not exist.
    Try,
    Never,
}

/// How a job has ended, as the command hears it.
struct News {
    /// Missing if someone else has sent it. Then only they know its number.
    number: Option<u32>,
    name: String,
    /// What `MULO_NEWS` begins with. It is always a word of ours, because some programs take
    /// the first letter for an order.
    title: String,
    best: Option<BestRound>,
    /// Why it has failed, if it has.
    problem: Option<String>,
    results: Option<PathBuf>,
}

/// Runs the command whenever a job of ours ends, or a training that we have done alone.
pub async fn watch(node: &Node, mut jobs: Receiver<Arc<Job>>, mut errands: Receiver<Arc<Errand>>) {
    loop {
        let news = tokio::select! {
            job = jobs.recv() => job.map(|job| News::of(&job)),
            errand = errands.recv() => errand.map(|errand| News::of_errand(node, &errand)),
        };
        match news {
            Ok(Some(news)) => tell(node, &news).await,
            // It was cancelled, or so many have ended that the first are already forgotten.
            Ok(None) | Err(RecvError::Lagged(_)) => {}
            Err(RecvError::Closed) => return,
        }
    }
}

async fn tell(node: &Node, news: &News) {
    let Some(chosen) = node.queue.lent().notify else { return };
    if news.number.is_none() && !chosen.for_others_too {
        return;
    }
    if let Err(error) = run(&chosen.command, news).await {
        warn!("mulo notify: {error:#}");
    }
}

/// Does what our owner asks in the terminal.
pub async fn carry_out(node: &Node, wish: Wish) -> Result<Vec<String>> {
    match wish {
        Wish::Show => Ok(describe(node.queue.lent().notify.as_ref())),
        Wish::Choose(chosen) => {
            ensure!(!chosen.command.trim().is_empty(), "the command is empty");
            let lent = node.change_settings(|settings| {
                settings.notify = Some(chosen);
                Ok(())
            })?;
            Ok(describe(lent.notify.as_ref()))
        }
        Wish::Never => {
            let lent = node.change_settings(|settings| {
                settings.notify = None;
                Ok(())
            })?;
            Ok(describe(lent.notify.as_ref()))
        }
        Wish::Try => {
            let Some(chosen) = node.queue.lent().notify else {
                bail!("there is no command yet: choose one with \"mulo notify COMMAND\"");
            };
            let answer = run(&chosen.command, &News::pretend(&node.folder)).await?;
            let has_worked = "The command has ended well.".to_owned();
            Ok([answer, has_worked].into_iter().filter(|part| !part.is_empty()).collect())
        }
    }
}

fn describe(chosen: Option<&OwnCommand>) -> Vec<String> {
    let Some(OwnCommand { command, for_others_too }) = chosen else {
        return vec!["No command runs when a job ends.".into()];
    };
    let also = match for_others_too {
        true => ", or a training that this machine has done alone for someone else",
        false => "",
    };
    vec![
        format!("This runs when a job of yours is done or has failed{also}:"),
        format!("  {command}"),
        "To see whether it works, run \"mulo notify --try\". To remove it, \"mulo notify \
         --never\"."
            .into(),
    ]
}

/// Runs the command, and returns what it prints. Fails if it goes wrong or takes too long.
async fn run(command: &str, news: &News) -> Result<String> {
    run_for(command, news, LONGEST_RUN).await
}

async fn run_for(command: &str, news: &News, longest: Duration) -> Result<String> {
    // This also stops the programs that the command has started, which is more than we could
    // do from here. The first shell only joins the errors with the rest.
    let mut run = Command::new("timeout");
    run.arg("-k").arg(TIME_TO_STOP.as_secs().to_string()).arg(longest.as_secs().to_string());
    run.args(["sh", "-c", "exec sh -c \"$1\" 2>&1", "sh", command]);
    run.envs(news.variables());
    if let Some(home) = std::env::home_dir().filter(|home| home.is_dir()) {
        run.current_dir(home);
    }
    run.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut running = run.spawn().context("cannot start it")?;
    let mut output = running.stdout.take().context("it has no output")?;
    let mut answer = Vec::new();
    let read = async {
        (&mut output).take(LONGEST_ANSWER).read_to_end(&mut answer).await?;
        // If nobody read the rest, the command would get stuck.
        tokio::io::copy(&mut output, &mut sink()).await
    };
    // What the command has left behind may keep its output open for longer.
    let _ = timeout(longest + 2 * TIME_TO_STOP, read).await;
    let status = running.wait().await?;
    let answer = printable_lines(&String::from_utf8_lossy(&answer));
    if status.success() {
        return Ok(answer);
    }
    let what_it_said = if answer.is_empty() { "" } else { ". It has said:\n" };
    match status.code() {
        Some(code) if STOPPED.contains(&code) => {
            bail!("the command was stopped after {} s{what_it_said}{answer}", longest.as_secs())
        }
        Some(code) => bail!("the command has ended with error {code}{what_it_said}{answer}"),
        None => bail!("something else has stopped the command{what_it_said}{answer}"),
    }
}

impl News {
    /// Missing if our owner has cancelled the job, or if it goes on later.
    fn of(job: &Job) -> Option<News> {
        let report = job.progress.report();
        let problem = match report.end.clone()? {
            End::Done => None,
            End::Failed(reason) => Some(reason),
            End::Cancelled | End::Interrupted => return None,
        };
        let name = printable(&job.manifest.job.name);
        Some(News {
            number: Some(job.number),
            title: format!("Job {}, {name},", job.number),
            name,
            best: report.best.clone(),
            problem,
            results: Some(job.results.clone()),
        })
    }

    fn of_errand(node: &Node, errand: &Errand) -> Option<News> {
        let (best, problem) = errand.how_it_ended();
        // Whoever sends a job adds a number to its name, to tell those with the same one apart.
        let name = errand.name.rsplit_once('-').map_or(&*errand.name, |(name, _)| name);
        let name = printable(name);
        let requester = node.name_of(errand.requester);
        let title = format!("A training of {}, {name},", printable(&requester));
        Some(News { number: None, name, title, best, problem, results: None })
    }

    fn pretend(folder: &Path) -> News {
        News {
            number: Some(0),
            name: "trial".into(),
            title: "Job 0, trial,".into(),
            best: None,
            problem: None,
            results: Some(folder.join("trial")),
        }
    }

    fn variables(&self) -> [(&'static str, String); 6] {
        let reason: String = self
            .problem
            .iter()
            .flat_map(|problem| problem.lines())
            .map(printable)
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(LONGEST_REASON)
            .collect();
        let end = if self.problem.is_some() { "failed" } else { "done" };
        let results = self.results.as_ref().map(|folder| folder.display().to_string());
        [
            ("MULO_NEWS", self.in_one_line(&reason)),
            ("MULO_JOB", self.number.map(|number| number.to_string()).unwrap_or_default()),
            ("MULO_NAME", self.name.clone()),
            ("MULO_END", end.into()),
            ("MULO_REASON", reason),
            ("MULO_RESULTS", results.unwrap_or_default()),
        ]
    }

    /// For example `Job 12, unet-train, is done: the best loss is 0.0412`.
    fn in_one_line(&self, reason: &str) -> String {
        let title = &self.title;
        match (&self.problem, &self.best) {
            (Some(_), _) => {
                format!("{title} has failed: {}", reason.lines().next().unwrap_or_default())
            }
            (None, Some(best)) => format!("{title} is done: the best {}", best.in_words()),
            (None, None) => format!("{title} is done"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use super::*;

    const A_SECOND: Duration = Duration::from_secs(1);

    fn news() -> News {
        News::pretend(Path::new("/nowhere"))
    }

    /// Also what it has started must end, or it would stay there for ever.
    #[tokio::test]
    async fn a_command_that_hangs_is_stopped() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("late");
        let command = format!("echo wait; (sleep 3; touch {}) & sleep 1000", file.display());
        let start = Instant::now();
        let error = run_for(&command, &news(), A_SECOND).await.unwrap_err().to_string();
        assert_eq!(error, "the command was stopped after 1 s. It has said:\nwait");
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!fs::exists(file).unwrap());
    }

    #[tokio::test]
    async fn a_command_may_print_as_much_as_it_likes() {
        let answer = run("yes | head -c 5000000", &news()).await.unwrap();
        assert!(answer.len() <= LONGEST_ANSWER as usize && answer.starts_with("y\ny\n"));
    }

    /// The words of others must neither change what the command does nor keep it from
    /// starting.
    #[tokio::test]
    async fn whatever_others_have_written_is_only_text() {
        let reason = format!("$(touch /nowhere)\0\u{1b}[2J\nsecond\n{}", "long\n".repeat(100_000));
        let news = News { problem: Some(reason), ..news() };
        let answer = run("echo \"$MULO_NEWS\"; echo \"$MULO_REASON\" | head -n 2", &news).await;
        let expected = "Job 0, trial, has failed: $(touch /nowhere)\n$(touch /nowhere)\nsecond";
        assert_eq!(answer.unwrap(), expected);
    }
}
