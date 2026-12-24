//! A running node: its parts, and how they are put together.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use iroh::SecretKey;
use tracing::info;

use crate::ledger::Ledger;
use crate::machine::Machine;
use crate::net::protocol::Conversation;
use crate::net::{Network, NetworkOptions, NodeId, fingerprint};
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
    pub ledger: Ledger,
    pub queue: Arc<Queue>,
    pub runner: Arc<dyn Runner>,
    pub network: Network,
}

impl Node {
    /// Starts the node that lives in this folder. It can be reached by others
    /// once `net::run` is called.
    pub async fn start(folder: &Path, network: &NetworkOptions) -> Result<Arc<Node>> {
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
        Ok(Arc::new(Node {
            id: key.public(),
            name: lent.name.clone(),
            store,
            ledger: Ledger::open(&folder.join("ledger.sqlite"))?,
            network: Network::start(key, &lent.name, network).await?,
            queue: Queue::new(lent),
            runner: Arc::new(runner),
        }))
    }

    /// The nodes that can run units for this one right now, itself included.
    pub fn workers(&self) -> BTreeSet<NodeId> {
        let mut workers = self.network.connected();
        workers.insert(self.id);
        workers
    }

    /// How to call a node when speaking to our owner.
    pub fn name_of(&self, node: NodeId) -> String {
        if node == self.id {
            return self.name.clone();
        }
        let trusted = self.ledger.trusted_nodes().unwrap_or_default();
        let known = trusted.into_iter().find(|trusted| trusted.id == node);
        known.map_or_else(|| fingerprint(node), |trusted| trusted.name)
    }

    /// Starts a conversation with a worker. This node is a worker like any
    /// other, reached through memory instead of the network.
    pub async fn talk_to(self: &Arc<Node>, worker: NodeId) -> Result<Conversation> {
        if worker != self.id {
            return self.network.talk_to(worker).await;
        }
        let (ours, theirs) = Conversation::within_this_node();
        let node = self.clone();
        tokio::spawn(async move {
            if let Err(error) = worker::serve(&node, node.id, theirs).await {
                info!("could not run a unit of our own: {error:#}");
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
