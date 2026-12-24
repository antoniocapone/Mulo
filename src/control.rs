//! How commands such as `mulo submit` talk to the node running on this machine.
//!
//! They meet at a socket file in the node's folder, which only the owner can
//! open. Each message is a line of JSON.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tracing::warn;

use crate::node::Node;
use crate::progress::Progress;
use crate::scheduler;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Run a job. It is cancelled if whoever asked for it leaves.
    Submit { manifest: PathBuf, results: PathBuf },
}

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Line(String),
    Done,
    Failed(String),
}

/// Answers the commands of this machine's owner. Dropping this cancels the
/// commands that are still being carried out.
pub async fn listen(node: Arc<Node>, folder: &Path) -> Result<()> {
    let path = socket_path(folder);
    ensure!(
        UnixStream::connect(&path).await.is_err(),
        "a node is already running in {}",
        folder.display()
    );
    // Nobody answers there, so this is what a crash left behind.
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)
        .with_context(|| format!("cannot create the socket {}", path.display()))?;
    let mut commands = JoinSet::new();
    loop {
        tokio::select! {
            connection = listener.accept() => {
                let (stream, _) = connection?;
                commands.spawn(answer(node.clone(), stream));
            }
            Some(ended) = commands.join_next() => {
                if let Ok(Err(error)) = ended {
                    warn!("a command was interrupted: {error:#}");
                }
            }
        }
    }
}

async fn answer(node: Arc<Node>, stream: UnixStream) -> Result<()> {
    let (from, mut to) = stream.into_split();
    let mut from = BufReader::new(from);
    let mut request = String::new();
    from.read_line(&mut request).await?;
    let request = serde_json::from_str(&request).context("this command is of another version")?;

    let (progress, mut lines) = Progress::new();
    let mut work = Box::pin(carry_out(node, request, progress));
    let result = loop {
        tokio::select! {
            // Show what happened before saying that it is over.
            biased;
            Some(line) = lines.recv() => send(&mut to, Reply::Line(line)).await?,
            result = &mut work => break result,
            // Whoever gave the command has gone. Dropping the work cancels it.
            _ = from.read_u8() => return Ok(()),
        }
    };
    while let Ok(line) = lines.try_recv() {
        send(&mut to, Reply::Line(line)).await?;
    }
    let end = result.map_or_else(|error| Reply::Failed(format!("{error:#}")), |()| Reply::Done);
    send(&mut to, end).await
}

async fn carry_out(node: Arc<Node>, request: Request, progress: Progress) -> Result<()> {
    match request {
        Request::Submit { manifest, results } => {
            scheduler::run_job(node, &manifest, &results, progress).await
        }
    }
}

async fn send(to: &mut (impl AsyncWriteExt + Unpin), reply: Reply) -> Result<()> {
    let mut line = serde_json::to_vec(&reply)?;
    line.push(b'\n');
    Ok(to.write_all(&line).await?)
}

/// Gives a command to the node and shows its answer.
pub async fn ask(folder: &Path, request: Request) -> Result<()> {
    let stream = UnixStream::connect(socket_path(folder))
        .await
        .context("the node is not running: start it with \"mulo start\"")?;
    let (from, mut to) = stream.into_split();
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    to.write_all(&line).await?;

    let mut replies = BufReader::new(from).lines();
    while let Some(reply) = replies.next_line().await? {
        match serde_json::from_str(&reply)? {
            Reply::Line(line) => println!("{line}"),
            Reply::Done => return Ok(()),
            Reply::Failed(reason) => bail!(reason),
        }
    }
    bail!("the node has stopped")
}

fn socket_path(folder: &Path) -> PathBuf {
    folder.join("control.sock")
}
