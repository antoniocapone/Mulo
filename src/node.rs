//! A running node: its parts, and how they are put together.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use iroh::SecretKey;
use tracing::{info, warn};

use crate::machine::Machine;
use crate::net::NodeId;
use crate::net::protocol::Conversation;
use crate::queue::Queue;
use crate::runner::Runner;
use crate::runner::docker::DockerRunner;
use crate::settings::Settings;
use crate::store::Store;
use crate::worker;

pub struct Node {
    pub id: NodeId,
    pub name: String,
    pub store: Arc<Store>,
    pub queue: Arc<Queue>,
    pub runner: Arc<dyn Runner>,
}

impl Node {
    /// Starts the node that lives in this folder.
    pub async fn start(folder: &Path) -> Result<Arc<Node>> {
        create_private_folder(folder)?;
        let settings = Settings::load(folder)?;
        let key = read_or_create_key(folder)?;
        let machine = Machine::inspect();
        if let Err(reason) = &machine.gpu {
            info!("lending no GPU: {reason:#}");
        }
        let mut lent = settings.clone();
        lent.gpu &= machine.gpu.is_ok();

        let store = Arc::new(Store::open(folder.join("files"), settings.cache)?);
        let runner = DockerRunner::start(folder, store.clone(), &lent, &machine).await?;
        Ok(Node::assemble(key, lent, store, Arc::new(runner)))
    }

    /// Puts a node together. Tests use this with a runner of their own.
    pub fn assemble(
        key: SecretKey,
        settings: Settings,
        store: Arc<Store>,
        runner: Arc<dyn Runner>,
    ) -> Arc<Node> {
        let name = settings.name.clone();
        Arc::new(Node { id: key.public(), name, store, queue: Queue::new(settings), runner })
    }

    /// The nodes that may run units for this one, starting with itself.
    pub fn workers(&self) -> Vec<NodeId> {
        vec![self.id]
    }

    pub fn name_of(&self, node: NodeId) -> String {
        if node == self.id { self.name.clone() } else { node.fmt_short().to_string() }
    }

    /// Starts a conversation with a worker. This node is a worker like any
    /// other, reached through memory instead of the network.
    pub async fn talk_to(self: &Arc<Node>, _worker: NodeId) -> Result<Conversation> {
        let (ours, theirs) = Conversation::within_this_node();
        let node = self.clone();
        tokio::spawn(async move {
            if let Err(error) = worker::serve(&node, node.id, theirs).await {
                warn!("could not run a unit of our own: {error:#}");
            }
        });
        Ok(ours)
    }
}

/// Creates a folder that only its owner can look into.
fn create_private_folder(folder: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .with_context(|| format!("cannot create the folder {}", folder.display()))
}

/// Reads the secret key that is this node's identity, or creates one the first
/// time.
pub fn read_or_create_key(folder: &Path) -> Result<SecretKey> {
    let path = folder.join("identity.key");
    if path.exists() {
        let bytes = fs::read(&path)?;
        let bytes: [u8; 32] = bytes
            .try_into()
            .ok()
            .with_context(|| format!("{} does not hold a valid key", path.display()))?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    file.write_all(&key.to_bytes())?;
    Ok(key)
}
