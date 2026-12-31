//! A running node: its parts, and how they are put together.

use std::collections::BTreeSet;
use std::fs::{self, File, TryLockError};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use iroh::SecretKey;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::dispatcher::Dispatcher;
use crate::errands::Errands;
use crate::files;
use crate::jobs::Jobs;
use crate::ledger::Ledger;
use crate::load::Gauges;
use crate::machine::{self, Machine};
use crate::net::protocol::Conversation;
use crate::net::waking::Waking;
use crate::net::{self, Network, NetworkOptions, NodeId, fingerprint, names};
use crate::page::access::Access;
use crate::quantity::Hours;
use crate::queue::Queue;
use crate::runner::Runner;
use crate::runner::docker::DockerRunner;
use crate::settings::{Changes, Settings};
use crate::store::Store;

pub struct Node {
    pub id: NodeId,
    /// What others call this machine. Our owner may change it at any time.
    pub name: watch::Sender<String>,
    pub folder: PathBuf,
    /// Keeps other nodes out of the folder.
    pub lock: File,
    /// Held while the settings change. Otherwise, of two changes made at the
    /// same time, one could undo the other.
    pub changing_settings: Mutex<()>,
    pub machine: Machine,
    /// How busy the machine is.
    pub gauges: Gauges,
    pub store: Arc<Store>,
    pub ledger: Arc<Ledger>,
    pub queue: Arc<Queue>,
    pub runner: Arc<dyn Runner>,
    pub network: Network,
    /// What this node is doing for its owner.
    pub jobs: Jobs,
    /// Where the jobs go that only one machine at a time can do.
    pub dispatcher: Dispatcher,
    /// What this node does for others while they are away.
    pub errands: Errands,
    /// Who may use the page.
    pub access: Access,
}

impl Node {
    /// Starts the node that lives in this folder. It can be reached by others
    /// once `net::run` is called.
    pub async fn start(folder: &Path, network: &NetworkOptions) -> Result<Arc<Node>> {
        create_private_folder(folder)?;
        let lock = lock(folder)?;
        let (key, ledger) = open_identity(folder)?;
        let (id, ledger) = (key.public(), Arc::new(ledger));
        let machine = Machine::inspect();
        if let Err(reason) = &machine.gpu {
            info!("lending no GPU: {reason:#}");
        }
        let settings = Settings::load(folder)?.possible_on(&machine);
        let name = watch::Sender::new(names::clean(&settings.name, id));

        let store = Arc::new(Store::open(folder.join("files"), settings.cache)?);
        let jobs = Jobs::open(&folder.join("jobs.sqlite"))?;
        let errands = Errands::open(&folder.join("errands.sqlite"), &store)?;
        let runner = DockerRunner::start(folder, store.clone(), &settings, &machine).await?;
        Ok(Arc::new(Node {
            access: Access::new(&key),
            gauges: Gauges::new(machine.gpu.is_ok().then_some(machine::ask_gpu)),
            id,
            network: Network::start(key, name.subscribe(), network).await?,
            name,
            folder: folder.to_owned(),
            lock,
            changing_settings: Mutex::default(),
            queue: Queue::new(
                id,
                ledger.clone(),
                settings,
                machine.gpu.as_ref().ok().and_then(|gpu| gpu.memory),
            ),
            machine,
            store,
            ledger,
            runner: Arc::new(runner),
            jobs,
            dispatcher: Dispatcher::default(),
            errands,
        }))
    }

    /// Stops everything that runs here, for our owner and for others, and says
    /// goodbye to the other nodes.
    pub async fn close(&self) -> Result<()> {
        self.queue.close();
        // This comes before our jobs stop. Otherwise the machines that work for them would
        // believe that our owner has cancelled them.
        self.network.say_goodbye();
        self.jobs.stop_everything().await;
        self.errands.close(&self.store).await;
        self.network.close().await;
        self.runner.stop_everything().await
    }

    /// Changes what this node lends, from now on and when it starts again.
    pub fn share(&self, changes: &Changes) -> Result<Settings> {
        self.change_settings(|settings| settings.change(changes, &self.machine))
    }

    /// Changes the settings, from now on and when this node starts again. Also takes note
    /// of what our owner has changed by hand.
    pub fn change_settings(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<()>,
    ) -> Result<Settings> {
        let _alone = self.changing_settings.lock().unwrap();
        let before = Settings::load(&self.folder)?;
        let mut settings = before.clone();
        change(&mut settings)?;
        if settings != before {
            settings.save(&self.folder)?;
        }
        let settings = settings.possible_on(&self.machine);
        self.store.set_limit(settings.cache);
        self.queue.change_settings(settings.clone());
        Ok(settings)
    }

    /// Changes what others call this machine, from now on and when it starts
    /// again. Returns the new name.
    pub fn rename(&self, name: &str) -> Result<String> {
        let _alone = self.changing_settings.lock().unwrap();
        let name = names::check(name)?;
        let settings = Settings { name: name.clone(), ..Settings::load(&self.folder)? };
        settings.save(&self.folder)?;
        self.name.send_replace(name.clone());
        Ok(name)
    }

    pub fn name(&self) -> String {
        self.name.borrow().clone()
    }

    /// How others can wake this machine, if they may. Missing while its owner has
    /// taken it back.
    pub fn waking(&self) -> Option<Waking> {
        let lent = self.queue.lent();
        let cards = self.network.wired_cards().into_iter().map(|card| card.address);
        let cards: Vec<_> = cards.collect();
        let may_wake = lent.wake && lent.stop_at.is_none() && lent.hours != Hours::Never;
        (may_wake && !cards.is_empty()).then_some(Waking { cards, hours: lent.hours })
    }

    /// Where our owner can open the page, within a minute.
    pub fn page_address(&self) -> String {
        format!("http://127.0.0.1:{}/#code={}", self.network.port(), self.access.new_code())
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
            return self.name();
        }
        let trusted = self.ledger.trusted_nodes().unwrap_or_default();
        let known = trusted.into_iter().find(|trusted| trusted.id == node);
        known.map_or_else(|| fingerprint(node), |trusted| trusted.name().to_owned())
    }

    /// Writes down how fast files travel to another machine and from it, so that
    /// we still know after a restart.
    pub fn remember_line(&self, other: NodeId) {
        let line = self.network.traffic_with(other).line();
        if let Err(error) = self.ledger.remember_line(other, line) {
            warn!("cannot remember the line to {}: {error:#}", self.name_of(other));
        }
    }

    pub fn names_of(&self, nodes: &BTreeSet<NodeId>) -> Vec<String> {
        nodes.iter().map(|node| self.name_of(*node)).collect()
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
            if let Err(error) = net::answer(&node, node.id, theirs).await {
                info!("could not run a unit of our own: {error:#}");
            }
        });
        Ok(ours)
    }
}

/// Creates a folder that only its owner can look into.
pub fn create_private_folder(folder: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .with_context(|| format!("cannot create the folder {}", folder.display()))
}

/// Takes a folder for one node, until it ends or crashes. A second node there
/// would remove the containers of the first one, as if a crash had left them.
pub fn lock(folder: &Path) -> Result<File> {
    let lock = File::open(folder)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => {
            bail!("a node is already running in {}", folder.display())
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("cannot lock the folder {}", folder.display()))
        }
    }
}

/// Opens the two files that make this node and no other: its key and its ledger.
pub fn open_identity(folder: &Path) -> Result<(SecretKey, Ledger)> {
    let key = read_or_create_key(folder).with_context(|| cannot_use(folder, "identity.key"))?;
    let ledger = Ledger::open(&folder.join("ledger.sqlite"), key.clone())
        .with_context(|| cannot_use(folder, "ledger.sqlite"))?;
    Ok((key, ledger))
}

fn cannot_use(folder: &Path, file: &str) -> String {
    format!(
        "cannot use {}. If it is damaged, bring back a backup with \"mulo restore\", or delete \
         identity.key and ledger.sqlite to begin again as a new node",
        folder.join(file).display()
    )
}

/// Reads the secret key that is this node's identity, or creates one the first
/// time.
pub fn read_or_create_key(folder: &Path) -> Result<SecretKey> {
    let path = folder.join("identity.key");
    if path.exists() {
        let bytes: Result<[u8; 32], _> = fs::read(&path)?.try_into();
        return Ok(SecretKey::from_bytes(&bytes.ok().context("the key is not 32 bytes long")?));
    }
    let key = SecretKey::generate();
    files::write(&path, &key.to_bytes())?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_folder_has_room_for_only_one_node() {
        let folder = tempfile::tempdir().unwrap();
        let _first = lock(folder.path()).unwrap();
        let second = Node::start(folder.path(), &NetworkOptions::default()).await;
        let reason = second.err().unwrap().to_string();
        assert!(reason.contains("already running"), "{reason}");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_node_with_a_damaged_key_or_ledger_does_not_become_another_node() {
        let folder = tempfile::tempdir().unwrap();
        let (key, _) = open_identity(folder.path()).unwrap();
        let mut wrong_bit = key.to_bytes();
        wrong_bit[7] ^= 1;
        let damages = [
            ("identity.key", wrong_bit.to_vec()),
            ("identity.key", b"too short".to_vec()),
            ("ledger.sqlite", b"not a ledger".repeat(100)),
        ];
        for (file, damaged) in damages {
            let path = folder.path().join(file);
            let good = fs::read(&path).unwrap();
            fs::write(&path, damaged).unwrap();
            let error = open_identity(folder.path()).err().unwrap().to_string();
            assert!(error.contains("mulo restore"), "{error}");
            fs::write(&path, good).unwrap();
        }
        assert_eq!(open_identity(folder.path()).unwrap().0.public(), key.public());

        fs::remove_file(folder.path().join("identity.key")).unwrap();
        for start in ["the first", "the second"] {
            assert!(open_identity(folder.path()).is_err(), "{start} time without its key");
        }
    }
}
