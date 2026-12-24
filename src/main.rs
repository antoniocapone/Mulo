//! The `mulo` command.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use mulo::control::{self, Request};
use mulo::job::Manifest;
use mulo::node::Node;
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;

/// Share computing power for neural networks with the machines around you.
#[derive(Parser)]
struct Arguments {
    /// Where this node keeps its identity, settings and files
    #[arg(long, global = true, value_name = "FOLDER")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the node, which lends this machine and carries out your jobs
    Start,
    /// Run a job and save its results
    Submit {
        /// The file that describes the job, such as examples/unet/train.toml
        manifest: PathBuf,
        /// Where to save the results [default: results/<name of the job>]
        #[arg(long, value_name = "FOLDER")]
        results: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let arguments = Arguments::parse();
    let home = arguments.home.or_else(default_home).context("choose a folder with --home")?;

    match arguments.command {
        Command::Start => {
            let node = Node::start(&home).await?;
            info!("{} is ready", node.name);
            let result = tokio::select! {
                result = control::listen(node.clone(), &home) => result,
                result = wait_until_asked_to_stop() => result,
            };
            info!("closing");
            node.runner.stop_everything().await?;
            result
        }
        Command::Submit { manifest, results } => {
            // Mistakes in the manifest are best shown before anything starts.
            let name = Manifest::read(&manifest)?.job.name;
            let results = results.unwrap_or_else(|| PathBuf::from("results").join(name));
            let request = Request::Submit {
                manifest: std::path::absolute(manifest)?,
                results: std::path::absolute(results)?,
            };
            control::ask(&home, request).await
        }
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
