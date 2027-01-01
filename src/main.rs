//! The `mulo` command.

use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use mulo::backup::{self, Restored};
use mulo::commands::{Request, Submission};
use mulo::drawing::Drawing;
use mulo::install::{News, tell_systemd};
use mulo::net::{self, NetworkOptions, fingerprint};
use mulo::node::Node;
use mulo::notes::NoteChanges;
use mulo::own_command::{self, OwnCommand, Wish};
use mulo::page::{self, access::OwnerOnly};
use mulo::settings::Changes;
use mulo::{
    awake, control, desktop, errands, install, jobs, new_job, notifications, power, prepare, store,
};
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::prelude::*;

/// Share computing power for neural networks with the machines around you.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// Where this node keeps its identity, settings and files
    #[arg(long, global = true, value_name = "FOLDER")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Build the image that jobs run in. The first time, this downloads PyTorch
    /// and takes some minutes
    Prepare,
    /// Run the node, which lends this machine and carries out your jobs
    Start {
        /// The UDP port where other nodes reach this one. The page has the TCP
        /// port with the same number
        #[arg(long, default_value_t = net::DEFAULT_PORT)]
        port: u16,
    },
    /// Use the node from a page in the browser
    Open,
    /// Make a folder with a small training that works as it is, to put your own
    /// network and data in it
    New {
        /// The folder to make, such as my-training. The job is called like it
        folder: PathBuf,
    },
    /// Run a job and save its results
    Submit {
        /// The file that describes the job, such as examples/unet/train.toml. With
        /// more than one, each job waits for those whose results it needs
        #[arg(required = true, value_name = "MANIFEST")]
        manifests: Vec<PathBuf>,
        /// Where to save them [default: results/NAME, next to the manifest, or
        /// results/NAME-2 and so on for those who send it again]
        #[arg(long, value_name = "FOLDER")]
        results: Option<PathBuf>,
        /// Let only this machine work on it, as named by "mulo peers". Repeat
        /// this to choose more than one
        #[arg(long, value_name = "MACHINE")]
        on: Vec<String>,
        /// Split each round into this many units, instead of those that the manifest
        /// says. With 1, one machine at a time does the whole job
        #[arg(long, value_name = "NUMBER")]
        units: Option<u32>,
        /// Change one of the [settings] of the manifest, for these jobs only
        #[arg(long, value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// Send a job for each of these values of a setting, to find out which is the best.
        /// With more settings, there is a job for every combination
        #[arg(long = "try", value_name = "NAME=VALUE,VALUE")]
        tried: Vec<String>,
        /// Let it come before your other jobs, as with "mulo first"
        #[arg(long)]
        first: bool,
    },
    /// Before you send a job, show which machines could run it, and how long each of
    /// them would take
    Where {
        /// The file that describes the job, such as examples/unet/train.toml
        manifest: PathBuf,
        /// As if you split each round into this many units
        #[arg(long, value_name = "NUMBER")]
        units: Option<u32>,
        /// As if you let it come before your other jobs
        #[arg(long)]
        first: bool,
    },
    /// Show the jobs that were sent, and how they are going
    Jobs {
        /// Show only those with all these words in their name, settings, note and so on
        words: Vec<String>,
    },
    /// Write something about a job, to find it again with "mulo jobs". Without options,
    /// show it
    Note {
        /// Its number, as shown by "mulo jobs"
        job: u32,
        #[command(flatten)]
        changes: NoteChanges,
    },
    /// Show how much space the results of old jobs take, and delete them if you like
    ///
    /// Without "--yes" it only shows it. The metrics of a job, its log and its recipe always
    /// stay.
    Clean {
        /// Their numbers. Without any, it shows all those that can be deleted
        jobs: Vec<u32>,
        /// Delete the results of these jobs. This cannot be undone
        #[arg(long = "yes", requires = "jobs")]
        is_sure: bool,
    },
    /// Watch what the script of a job prints, on whatever machine it runs. Ctrl-C only
    /// stops watching
    Watch {
        /// Its number, as shown by "mulo jobs"
        job: u32,
        /// Which script, if several run at the same time
        #[arg(long, value_name = "NUMBER")]
        screen: Option<usize>,
    },
    /// Compare the results of a job by the numbers that its script gives, such as
    /// a loss, or those of several jobs
    Metrics {
        /// Its number, as shown by "mulo jobs". With a manifest instead, such as
        /// train.toml, it shows all the jobs that you have sent with it, the best first
        #[arg(required = true, value_name = "JOB")]
        jobs: Vec<String>,
    },
    /// Stop a job. The results that are ready stay
    Cancel {
        /// Its number, as shown by "mulo jobs"
        job: u32,
    },
    /// Go on with a job that failed, was cancelled, or can do more rounds
    ///
    /// What is done stays. The manifest and the scripts are read again, so you
    /// can correct them first, or write a larger number of rounds.
    Resume {
        /// Its number, as shown by "mulo jobs"
        job: u32,
        /// From now on, let only this machine work on it. Repeat this to choose
        /// more than one
        #[arg(long, value_name = "MACHINE")]
        on: Vec<String>,
        /// From now on, let all machines work on it
        #[arg(long, conflicts_with = "on")]
        anywhere: bool,
        /// From now on, split each round into this many units
        #[arg(long, value_name = "NUMBER")]
        units: Option<u32>,
    },
    /// Let another machine go on with a job, from its last round
    ///
    /// What is done stays, and so do its files. If the job has a single unit, there is
    /// nothing to go on from, so it begins again.
    Move {
        /// Its number, as shown by "mulo jobs"
        job: u32,
        /// From now on, let only this machine work on it. Repeat this to choose
        /// more than one
        #[arg(long, value_name = "MACHINE", required_unless_present = "anywhere")]
        on: Vec<String>,
        /// From now on, let all machines work on it
        #[arg(long, conflicts_with = "on")]
        anywhere: bool,
        /// Move it even if it has to begin again from nothing
        #[arg(long)]
        start_again: bool,
    },
    /// Let a job come before your others
    ///
    /// It starts as soon as the round that is running on its machine is over. Then the
    /// job that was there goes on from that round.
    First {
        /// Its number, as shown by "mulo jobs"
        job: u32,
    },
    /// Show the nodes around this one, and which of them are trusted
    Peers,
    /// Test how fast files can travel to other machines and from them. This takes
    /// a few seconds for each
    Speed {
        /// Test only these, as named by "mulo peers"
        #[arg(value_name = "MACHINE")]
        machines: Vec<String>,
    },
    /// Let a node use this machine, and use it in return
    Trust {
        /// Its fingerprint, as shown by "mulo peers", or its whole key
        node: String,
        /// Where it is, if it cannot be found by itself
        #[arg(long, value_name = "IP:PORT")]
        address: Option<SocketAddr>,
    },
    /// Stop trusting a node
    Distrust {
        /// Its fingerprint, as shown by "mulo peers"
        node: String,
    },
    /// Choose what others call this machine
    Rename {
        /// The new name, such as "office pc"
        name: String,
    },
    /// Choose what you call another machine. Nobody else will know
    Nickname {
        /// The machine, as named by "mulo peers", or its fingerprint
        machine: String,
        /// Such as "attic". Leave it out to call the machine as others do
        nickname: Option<String>,
    },
    /// Choose how much of this machine to lend. Without options, show it
    Share(Changes),
    /// Choose a command that runs when a job ends, for example to get a message on your
    /// phone. Without options, show it. The guide is in docs/notify.md
    Notify {
        /// For the shell. Write it between single quotes. It finds what has happened in
        /// "$MULO_NEWS"
        command: Option<String>,
        /// Run it also for a training of someone else, if this machine has done it alone
        #[arg(long, requires = "command")]
        for_others_too: bool,
        /// Run it now, for a job that does not exist, and show what it prints
        #[arg(long, conflicts_with_all = ["command", "never"])]
        r#try: bool,
        /// Do not run any command from now on
        #[arg(long, conflicts_with = "command")]
        never: bool,
    },
    /// Show how much work the other nodes did for this one, and the opposite
    Credits,
    /// Save the identity of this node, its settings and its credits in a file
    Backup {
        /// Where to save them [default: mulo-NAME-DATE.tar, in this folder]
        file: Option<PathBuf>,
    },
    /// Bring back a node from its backup, for example on a new computer
    Restore {
        /// The file that "mulo backup" has written
        file: PathBuf,
    },
    /// Put Mulo in the menu of programs, and run the node whenever you are
    /// logged in
    Install {
        /// The same as in "mulo start"
        #[arg(long, default_value_t = net::DEFAULT_PORT)]
        port: u16,
    },
    /// Undo "mulo install". The node keeps its identity, settings, credits and
    /// jobs
    Uninstall,
}

#[tokio::main]
async fn main() -> Result<()> {
    start_logging()?;
    let arguments = Arguments::parse();
    let home = arguments.home.or_else(default_home).context("choose a folder with --home")?;
    let home = std::path::absolute(home)?;

    let request = match arguments.command {
        Command::Prepare => return prepare().await,
        Command::Start { port } => {
            let result = start(&home, port).await;
            return result.inspect_err(|error| tell_systemd(News::Failed(error)));
        }
        Command::Open => return open_page(&home).await,
        Command::Install { port } => return install(&home, port).await,
        Command::Uninstall => return uninstall(&home),
        Command::New { folder } => return make_job(&folder),
        Command::Backup { file } => return save(&home, file),
        Command::Restore { file } => return restore(&home, &file).await,
        Command::Watch { job, screen } => return watch(&home, job, screen).await,
        // The node runs in a folder of its own, so it needs whole paths.
        Command::Submit { manifests, results, on, units, set, tried, first } => {
            Request::Submit(Submission {
                manifests: manifests.iter().map(std::path::absolute).collect::<Result<_, _>>()?,
                results: results.map(std::path::absolute).transpose()?,
                on,
                units,
                set,
                tried,
                first,
                follow: true,
            })
        }
        Command::Where { manifest, units, first } => {
            Request::ShowCandidates { manifest: std::path::absolute(manifest)?, units, first }
        }
        Command::Jobs { words } if words.is_empty() => Request::ShowJobs,
        Command::Jobs { words } => Request::FindJobs { words: words.join(" ") },
        Command::Note { job, changes } => Request::Annotate { job, changes },
        Command::Clean { jobs, is_sure } => Request::Clean { jobs, is_sure },
        Command::Metrics { jobs } => ask_for_metrics(&jobs)?,
        Command::Cancel { job } => Request::Cancel { job },
        Command::Resume { job, on, anywhere, units } => {
            let on = (anywhere || !on.is_empty()).then_some(on);
            Request::Resume { job, on, units, follow: true }
        }
        Command::Move { job, on, anywhere: _, start_again } => {
            Request::Move { job, on, start_again }
        }
        Command::First { job } => Request::PutFirst { job },
        Command::Peers => Request::ShowPeers,
        Command::Speed { machines } => Request::TestLines { machines },
        Command::Trust { node, address } => Request::Trust { node, address },
        Command::Distrust { node } => Request::Distrust { node },
        Command::Rename { name } => Request::Rename { name },
        Command::Nickname { machine, nickname } => Request::Nickname { machine, nickname },
        Command::Share(changes) => Request::Share(changes),
        Command::Credits => Request::ShowCredits,
        Command::Notify { r#try: true, .. } => Request::Notify(Wish::Try),
        Command::Notify { never: true, .. } => Request::Notify(Wish::Never),
        Command::Notify { command, for_others_too, .. } => Request::Notify(match command {
            Some(command) => Wish::Choose(OwnCommand { command, for_others_too }),
            None => Wish::Show,
        }),
    };
    let is_job = matches!(request, Request::Submit(_) | Request::Resume { .. });
    tokio::select! {
        result = control::ask(&home, request, |line| writeln!(io::stdout(), "{line}")) => result,
        _ = tokio::signal::ctrl_c(), if is_job => {
            // Ctrl-C has stopped also whoever was reading, as in "mulo submit | tee".
            eprintln!("\nwhat you have sent goes on: see \"mulo jobs\" and \"mulo cancel\"");
            Ok(())
        }
    }
}

/// Shows what a script of a job prints, until the job ends or our owner has seen enough.
/// Those of some jobs, or a comparison of all that were sent with the same manifest.
fn ask_for_metrics(jobs: &[String]) -> Result<Request> {
    let numbers = jobs.iter().map(|job| job.parse()).collect::<Result<Vec<u32>, _>>();
    match (numbers, jobs) {
        (Ok(jobs), _) => Ok(Request::ShowMetrics { jobs }),
        (_, [manifest]) => Ok(Request::ShowRanking { manifest: std::path::absolute(manifest)? }),
        _ => bail!("write the numbers of some jobs, or a single manifest"),
    }
}

async fn watch(home: &Path, job: u32, screen: Option<usize>) -> Result<()> {
    let mut drawing = Drawing::new(io::stdout(), io::stdout().is_terminal());
    let result = tokio::select! {
        result = control::watch(home, job, screen, |update| drawing.show(&update)) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    drawing.end()?;
    result
}

/// Shows what the node does, and what goes wrong in the libraries it uses. For
/// more, set the variable RUST_LOG, for example to "mulo=debug".
fn start_logging() -> Result<()> {
    let wanted = std::env::var("RUST_LOG").unwrap_or("warn,mulo=info".into());
    let wanted: Targets = wanted.parse().context("RUST_LOG is not valid")?;
    let lines = tracing_subscriber::fmt::layer()
        .with_target(false)
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal());
    tracing_subscriber::registry().with(lines.with_filter(wanted)).init();
    Ok(())
}

/// Runs the node until its owner stops it.
async fn start(home: &Path, port: u16) -> Result<()> {
    let node = Node::start(home, &NetworkOptions { port, ..Default::default() }).await?;
    let browsers = OwnerOnly::listen(node.network.port()).await?;
    let commands = control::listen(home)?;
    let ended_jobs = node.jobs.ended.subscribe();
    let all_that_ends = (node.jobs.ended.subscribe(), node.errands.ended.subscribe());
    info!("{} is ready, with the fingerprint {}", node.name(), fingerprint(node.id));
    info!("to use it from a page in the browser, run \"mulo open\"");
    tell_systemd(News::Ready);
    jobs::go_on(&node);
    errands::go_on(&node);
    let result = tokio::select! {
        result = control::serve(node.clone(), commands) => result,
        result = page::serve(node.clone(), browsers) => result,
        result = net::run(node.clone()) => result,
        result = notifications::show(ended_jobs) => result,
        () = own_command::watch(&node, all_that_ends.0, all_that_ends.1) => Ok(()),
        () = power::watch(&node.queue) => Ok(()),
        () = awake::watch(&node) => Ok(()),
        () = store::watch(&node.store) => Ok(()),
        result = wait_until_asked_to_stop() => result,
    };
    info!("closing");
    node.close().await?;
    result
}

/// Opens the page of the node. Whoever does this from the menu of programs has
/// no terminal, so what goes wrong must also appear on the screen.
async fn open_page(home: &Path) -> Result<()> {
    let result = try_to_open_page(home).await;
    if let Err(error) = &result
        && !io::stderr().is_terminal()
    {
        desktop::notify("Cannot open the page", &format!("{error:#}")).await;
    }
    result
}

async fn try_to_open_page(home: &Path) -> Result<()> {
    if !control::node_is_running(home).await && install::is_installed(home) {
        install::start_node()?;
    }
    let mut address = String::new();
    let keep = |line| {
        address = line;
        Ok(())
    };
    control::ask(home, Request::OpenPage, keep).await?;
    println!("The page is at this address, which works once and for a minute:\n{address}");
    desktop::open(&address).await
}

async fn prepare() -> Result<()> {
    prepare::build_image().await?;
    println!("\nThe image is ready. If the node is running, start it again to use it.");
    Ok(())
}

async fn install(home: &Path, port: u16) -> Result<()> {
    let program = install::install(home, port).await?;
    println!("Mulo is in the menu of programs, and its node runs whenever you are logged in.");
    println!("It is running now. To undo this, run \"mulo uninstall\".");
    if program != std::env::current_exe()? {
        println!("\nThe program is now {}, so you can delete this copy.", program.display());
        println!(
            "If a terminal does not find \"mulo\", log in again or add its folder to your PATH."
        );
    }
    Ok(())
}

fn uninstall(home: &Path) -> Result<()> {
    let program = install::uninstall(home)?;
    println!("The node has stopped, and Mulo is no longer in the menu of programs.");
    println!("Its identity, settings, credits and jobs are still in {},", home.display());
    println!("and the program is still {}.", program.display());
    Ok(())
}

fn make_job(folder: &Path) -> Result<()> {
    new_job::make(&std::path::absolute(folder)?)?;
    let (manifest, script) = (folder.join("job.toml"), folder.join("code/train.py"));
    let (manifest, script) = (manifest.display(), script.display());
    println!("{} has a small training that works as it is. To try it, run:\n", folder.display());
    println!("    mulo submit {manifest}\n");
    println!("To make it yours, change these files:\n");
    println!("    {script}   the network, the data and how to train");
    println!("    {manifest}        what to run, how many rounds, and what it needs");
    Ok(())
}

fn save(home: &Path, file: Option<PathBuf>) -> Result<()> {
    let file = file.map_or_else(|| backup::usual_name(home).map(PathBuf::from), Ok)?;
    let file = std::path::absolute(file)?;
    backup::save(home, &file)?;
    println!("Saved in {}.", file.display());
    println!("Keep it where only you can read it: whoever has it can pass for this machine.");
    Ok(())
}

async fn restore(home: &Path, file: &Path) -> Result<()> {
    let is_installed = install::is_installed(home);
    if is_installed {
        install::stop_node()?;
    }
    install::check_that_no_terminal_runs(home).await?;
    let restored = backup::restore(file, home);
    if let Ok(restored) = &restored {
        tell_what_came_back(restored);
    }
    // Whatever has happened, there is a node to go on with.
    if is_installed {
        install::start_node()?;
        println!("The node is running.");
    } else if restored.is_ok() {
        println!("To start it, run \"mulo install\" or \"mulo start\".");
    }
    restored.map(drop)
}

fn tell_what_came_back(node: &Restored) {
    println!("This machine is now {}, with the fingerprint {}.", node.name, fingerprint(node.id));
    println!("Do not use the old one any more: to the others, the two would be the same.");
    if !node.trusted.is_empty() {
        let names: Vec<&str> = node.trusted.iter().map(|other| other.name()).collect();
        println!("As on the day of the backup, it trusts {}.", names.join(", "));
    }
    if let Some(earlier) = &node.earlier {
        println!("The node that was here before is now in {}.", earlier.display());
    }
}

/// Returns when the owner presses Ctrl-C, closes the terminal or stops the
/// service.
async fn wait_until_asked_to_stop() -> Result<()> {
    let mut closed_terminal = signal(SignalKind::hangup())?;
    let mut stopped_service = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result?,
        _ = closed_terminal.recv() => {}
        _ = stopped_service.recv() => {}
    }
    Ok(())
}

fn default_home() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join(".local/share/mulo"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use clap::CommandFactory;
    use clap::error::ErrorKind;

    use super::*;

    /// All that people read to learn how to use Mulo.
    fn guides() -> Vec<String> {
        let project = Path::new(env!("CARGO_MANIFEST_DIR"));
        let pages = fs::read_dir(project.join("docs")).unwrap().map(|page| page.unwrap().path());
        let others = ["README.md", "examples/yolo/README.md"].map(|page| project.join(page));
        pages
            .chain(others)
            .filter(|page| page.extension().is_some_and(|kind| kind == "md"))
            .map(|page| fs::read_to_string(page).unwrap())
            .collect()
    }

    /// What is wrong with a command, which is not carried out.
    fn problem_with(command: &str) -> Option<ErrorKind> {
        Arguments::try_parse_from(words_of(command)).err().map(|error| error.kind())
    }

    /// What is between quotes, such as "office pc", is a single word.
    fn words_of(command: &str) -> Vec<&str> {
        let (before, quoted) = match command.find(['"', '\'']) {
            Some(start) => (&command[..start], &command[start..]),
            None => (command, ""),
        };
        let mut words: Vec<&str> = before.split_whitespace().collect();
        if let Some(quote) = quoted.chars().next() {
            let (word, rest) = quoted[1..].split_once(quote).expect("a quote does not end");
            words.push(word);
            words.extend(words_of(rest));
        }
        words
    }

    #[test]
    fn the_commands_in_the_guides_are_right() {
        for guide in guides() {
            // This is how to call a program that was just unpacked.
            let guide = guide.replace("./mulo ", "mulo ");
            // Some are on a line of their own, ready to be copied.
            let lines = guide.lines().map(|line| line.trim_start_matches([' ', '$']));
            for command in lines.filter(|line| line.starts_with("mulo ")) {
                assert_eq!(problem_with(command), None, "{command}");
            }
            // Others are in a sentence, which can leave out their arguments.
            for command in guide.split('`').filter(|text| text.starts_with("mulo ")) {
                let problem = problem_with(command);
                let is_fine = [ErrorKind::MissingRequiredArgument, ErrorKind::DisplayHelp];
                assert!(problem.is_none_or(|it| is_fine.contains(&it)), "{command}: {problem:?}");
            }
        }
    }

    #[test]
    fn the_guides_mention_every_command() {
        let guides = guides().concat();
        for command in Arguments::command().get_subcommands() {
            let command = format!("mulo {}", command.get_name());
            assert!(guides.contains(&command), "{command}");
        }
    }
}
