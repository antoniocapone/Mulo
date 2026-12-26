//! How commands such as `mulo share` talk to the node running on this machine.
//!
//! They meet at a socket file in the node's folder, which only the owner can
//! open. Each message is a line of JSON.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::warn;

use crate::commands::{self, Request};
use crate::node::Node;
use crate::text::for_the_terminal;

const LINES_WAITING: usize = 100;

#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    Line(String),
    Done,
    Failed(String),
}

/// Opens the place where the commands of this machine's owner arrive.
pub fn listen(folder: &Path) -> Result<UnixListener> {
    let path = socket_path(folder);
    // No other node can be running in this folder, so this is what a crash left
    // behind.
    let _ = fs::remove_file(&path);
    UnixListener::bind(&path)
        .with_context(|| format!("cannot create the socket {}", path.display()))
}

/// Answers the commands that arrive there.
pub async fn serve(node: Arc<Node>, listener: UnixListener) -> Result<()> {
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
    if from.read_line(&mut request).await? == 0 {
        // Someone only wanted to know whether the node is running.
        return Ok(());
    }
    let request = serde_json::from_str(&request).context("this command is of another version")?;

    let (listener, mut lines) = mpsc::channel(LINES_WAITING);
    let mut work = Box::pin(commands::carry_out(&node, request, &listener));
    let result = loop {
        tokio::select! {
            // Show what happened before saying that it is over.
            biased;
            Some(line) = lines.recv() => send(&mut to, Reply::Line(line)).await?,
            result = &mut work => break result,
            // Whoever gave the command has gone, and nobody needs the answer.
            _ = from.read_u8() => return Ok(()),
        }
    };
    while let Ok(line) = lines.try_recv() {
        send(&mut to, Reply::Line(line)).await?;
    }
    let end = result.map_or_else(|error| Reply::Failed(format!("{error:#}")), |()| Reply::Done);
    send(&mut to, end).await
}

async fn send(to: &mut (impl AsyncWriteExt + Unpin), reply: Reply) -> Result<()> {
    let mut line = serde_json::to_vec(&reply)?;
    line.push(b'\n');
    Ok(to.write_all(&line).await?)
}

pub async fn node_is_running(folder: &Path) -> bool {
    UnixStream::connect(socket_path(folder)).await.is_ok()
}

/// Gives a command to the node, and shows its answer line by line.
pub async fn ask(
    folder: &Path,
    request: Request,
    mut show: impl FnMut(String) -> io::Result<()>,
) -> Result<()> {
    let stream = UnixStream::connect(socket_path(folder)).await.ok();
    let stream = stream.context("the node is not running: start it with \"mulo start\"")?;
    let (from, mut to) = stream.into_split();
    let mut line = serde_json::to_vec(&request)?;
    line.push(b'\n');
    to.write_all(&line).await?;

    let mut replies = BufReader::new(from).lines();
    while let Some(reply) = replies.next_line().await? {
        match serde_json::from_str(&reply)? {
            Reply::Line(line) => match show(for_the_terminal(&line)) {
                // Whoever was reading has seen enough, as in "mulo jobs | head".
                Err(error) if error.kind() == ErrorKind::BrokenPipe => return Ok(()),
                shown => shown.context("cannot write the answer")?,
            },
            Reply::Done => return Ok(()),
            Reply::Failed(reason) => bail!(for_the_terminal(&reason)),
        }
    }
    bail!("the node has stopped. Its jobs go on when it starts again")
}

fn socket_path(folder: &Path) -> PathBuf {
    folder.join("control.sock")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply may quote what another machine has said.
    #[tokio::test]
    async fn a_reply_cannot_take_control_of_the_terminal() {
        let folder = tempfile::tempdir().unwrap();
        let node = listen(folder.path()).unwrap();
        let answer = async {
            let (stream, _) = node.accept().await.unwrap();
            let (from, mut to) = stream.into_split();
            BufReader::new(from).read_line(&mut String::new()).await.unwrap();
            send(&mut to, Reply::Line("pc\x1b[2J is away".into())).await.unwrap();
            send(&mut to, Reply::Failed("no\x07 luck".into())).await.unwrap();
        };
        let mut shown = Vec::new();
        let show = |line| {
            shown.push(line);
            Ok(())
        };
        let (error, ()) = tokio::join!(ask(folder.path(), Request::ShowPeers, show), answer);
        assert_eq!(error.unwrap_err().to_string(), "no luck");
        assert_eq!(shown, ["pc[2J is away"]);
    }
}
