//! Connections with the nodes that this one trusts.
//!
//! A connection works in both directions, so two nodes need only one. Both try
//! to open it, because a firewall may protect either of them. Everything is
//! encrypted, and each side proves who it is.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use futures_util::future::join_all;
use iroh::endpoint::{
    Connection, ConnectionError, Incoming, PortmapperConfig, QuicTransportConfig,
    TransportErrorCode, VarInt, presets,
};
use iroh::{Endpoint, EndpointAddr, SecretKey, TransportAddr};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use tracing::{debug, info};

use crate::asking::Asking;
use crate::availability::Availability;
use crate::collecting;
use crate::entrusting;
use crate::ledger::TrustedNode;
use crate::node::Node;
use crate::offers;
use crate::quantity::Alone;
use crate::statistics;
use crate::windows;
use crate::worker;
use discovery::Neighbours;
use presence::Presence;
use protocol::{Conversation, Message};
use speed::Traffic;
use waking::{Waking, WiredCard};

pub mod discovery;
mod introductions;
pub mod line;
pub mod names;
mod presence;
pub mod protocol;
mod receipts;
pub mod speed;
mod unwanted;
pub mod waking;

/// The public key of a node. Nobody can pretend to be this node without the
/// secret key that goes with it.
pub type NodeId = iroh::PublicKey;

pub const DEFAULT_PORT: u16 = 47600;
/// Nodes only connect if this text is the same. Its number has to grow when a
/// message changes so much that earlier versions would not understand it.
pub const PROTOCOL: &[u8] = b"mulo/4";
/// This one grows when there is something new to say, which earlier versions would not
/// understand. A node says its own when it introduces itself, so that others know.
const REVISION: u32 = WITH_ERRANDS;
/// Since this revision, nodes answer questions about how they are, what they could do for
/// a unit, and how fast the line to them is.
const WITH_QUESTIONS: u32 = 1;
/// Since this one, they pass on all that a unit shows on its screen.
pub const WITH_SCREENS: u32 = 2;
/// Since this one, they can go on with a training while its requester is away.
const WITH_ERRANDS: u32 = 3;
/// Since this one, a job can say how much memory of the GPU it needs.
pub const WITH_GPU_MEMORY: u32 = 3;
const TIME_BETWEEN_ATTEMPTS: Duration = Duration::from_secs(2);
const TIME_TO_CONNECT: Duration = Duration::from_secs(5);
/// With each node. There is one about its receipts, and one for every unit that
/// waits for its turn, runs, or waits to be paid.
const MOST_CONVERSATIONS: u32 = 64;
/// Why a connection was closed.
const NOT_TRUSTED: VarInt = VarInt::from_u32(1);
/// The node is stopping. It still wants what others are doing for it.
const LEAVING: VarInt = VarInt::from_u32(2);
/// How TLS says that two programs have no protocol in common.
const NO_COMMON_PROTOCOL: u8 = 120;
/// Anyone can make as many keys as they like, and ask with all of them.
const MOST_ASKING: usize = 10;
/// Whoever wants to connect tries again every few seconds.
const TIME_TO_GIVE_UP: Duration = Duration::from_secs(15);
/// How long before we lose a node one of us may have left, besides the time that it takes
/// to notice the silence.
const TIME_TO_NOTICE: Duration = Duration::from_secs(10);

pub struct NetworkOptions {
    pub port: u16,
    /// Whether to look for other nodes. Tests introduce them by hand instead.
    pub discover: bool,
    /// A node that says nothing for this long is considered gone.
    pub longest_silence: Duration,
    /// Where the network cards of this machine are described.
    pub cards: PathBuf,
    /// Who hears what should wake a machine. If this is missing, everybody around.
    pub listens: Option<SocketAddr>,
}

/// Why a node that we trust cannot be reached.
#[derive(Debug, Clone)]
pub enum Problem {
    /// It is there, but its owner has not decided to trust us.
    NotTrusted,
    /// It is there, but its version of Mulo does not understand ours.
    Incompatible,
    Other(String),
}

pub struct Network {
    endpoint: Endpoint,
    pub neighbours: Neighbours,
    /// Those that trust us already, and wait for our owner to trust them.
    pub asking: Asking<NodeId>,
    /// Two nodes that call each other at the same time end up with two
    /// connections. That does no harm, because both are served.
    connections: Mutex<Vec<Connection>>,
    /// Why some of the trusted nodes could not be reached.
    problems: Mutex<BTreeMap<NodeId, Problem>>,
    /// What each of the nodes that are connected has said last.
    said: Mutex<BTreeMap<NodeId, Said>>,
    /// When we and each node have lost sight of each other, the last time that we noticed.
    lost_at: Mutex<BTreeMap<NodeId, Instant>>,
    presence: Presence,
    longest_silence: Duration,
    /// How fast files travel between us and each of the other nodes.
    traffic: Mutex<BTreeMap<NodeId, Arc<Traffic>>>,
    /// Whoever tests a line holds this, so there is only one test at a time. It
    /// says from when another machine may test the line to this one.
    tests: tokio::sync::Mutex<Instant>,
    cards: PathBuf,
    listens: Option<SocketAddr>,
    /// Changes whenever a node arrives, leaves, or is lent in another way.
    changes: watch::Sender<()>,
    trust_changed: Notify,
}

/// The error of whoever wants to talk to a node that is not connected.
#[derive(Debug)]
struct NotConnected;

/// What we have to remember of an introduction.
#[derive(Clone, Copy, Default)]
struct Said {
    /// Until when the machine is lent.
    availability: Availability,
    /// The `REVISION` of the node.
    revision: u32,
    /// For how long it goes on with a training of ours while we are away.
    alone: Alone,
}

impl fmt::Display for NotConnected {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(text, "it is gone")
    }
}

impl std::error::Error for NotConnected {}

impl Default for NetworkOptions {
    fn default() -> NetworkOptions {
        NetworkOptions {
            port: DEFAULT_PORT,
            discover: true,
            longest_silence: Duration::from_secs(15),
            cards: waking::CARDS.into(),
            listens: None,
        }
    }
}

impl Network {
    /// The name of this node may change while it runs.
    pub async fn start(
        key: SecretKey,
        name: watch::Receiver<String>,
        options: &NetworkOptions,
    ) -> Result<Network> {
        let silence = options.longest_silence;
        let transport = QuicTransportConfig::builder()
            .max_idle_timeout(Some(silence.try_into()?))
            .keep_alive_interval(silence / 4)
            .max_concurrent_bidi_streams(MOST_CONVERSATIONS.into())
            .build();
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .alpns(vec![PROTOCOL.to_vec()])
            .transport_config(transport)
            // Never ask the router to let the Internet in.
            .portmapper_config(PortmapperConfig::Disabled)
            .clear_ip_transports()
            .bind_addr((Ipv4Addr::UNSPECIFIED, options.port))?
            .bind()
            .await
            .with_context(|| {
                format!("cannot use the UDP port {}: choose another with --port", options.port)
            })?;
        let network = Network {
            endpoint,
            neighbours: Neighbours::default(),
            asking: Asking::new(MOST_ASKING, TIME_TO_GIVE_UP),
            connections: Mutex::default(),
            problems: Mutex::default(),
            said: Mutex::default(),
            lost_at: Mutex::default(),
            presence: Presence::default(),
            longest_silence: silence,
            traffic: Mutex::default(),
            tests: tokio::sync::Mutex::new(Instant::now()),
            cards: options.cards.clone(),
            listens: options.listens,
            changes: watch::Sender::new(()),
            trust_changed: Notify::new(),
        };
        if options.discover {
            let (neighbours, own_address) =
                (network.neighbours.clone(), network.endpoint.watch_addr());
            tokio::spawn(neighbours.watch(own_address, name, network.port()));
        }
        Ok(network)
    }

    pub fn port(&self) -> u16 {
        self.endpoint.bound_sockets().first().map_or(0, SocketAddr::port)
    }

    /// The trusted nodes that can be reached right now.
    pub fn connected(&self) -> BTreeSet<NodeId> {
        self.connections.lock().unwrap().iter().map(|other| other.remote_id()).collect()
    }

    /// Whether every connection with a node has ended. This is known a moment before the
    /// node is no longer among those that are `connected`.
    pub fn has_hung_up(&self, node: NodeId) -> bool {
        let connections = self.connections.lock().unwrap();
        let mut its_own = connections.iter().filter(|other| other.remote_id() == node);
        its_own.all(|connection| connection.close_reason().is_some())
    }

    /// Why a trusted node cannot be reached, if we know.
    pub fn problem_with(&self, node: NodeId) -> Option<Problem> {
        self.problems.lock().unwrap().get(&node).cloned()
    }

    /// Until when another machine is lent, as far as we know.
    pub fn availability_of(&self, node: NodeId) -> Availability {
        self.what_said(node).availability
    }

    /// Whether a node that is connected can answer all that we may ask.
    pub async fn knows_our_questions(&self, node: NodeId) -> bool {
        self.knows(node, WITH_QUESTIONS).await
    }

    /// Whether a node that is connected knows this revision. If it has only just arrived,
    /// this waits until it has introduced itself.
    pub async fn knows(&self, node: NodeId, revision: u32) -> bool {
        let has_introduced_itself = |_: &()| self.said.lock().unwrap().contains_key(&node);
        let _ = self.changes().wait_for(has_introduced_itself).await;
        self.revision_of(node) >= revision
    }

    /// The last revision that a node knows, or 0 until it has introduced itself.
    pub fn revision_of(&self, node: NodeId) -> u32 {
        self.what_said(node).revision
    }

    fn what_said(&self, node: NodeId) -> Said {
        self.said.lock().unwrap().get(&node).copied().unwrap_or_default()
    }

    /// For how long a node goes on with a training of ours while we are away. Missing if it
    /// has not introduced itself yet, or has just left.
    pub fn time_alone_on(&self, node: NodeId) -> Option<Alone> {
        self.said.lock().unwrap().get(&node).map(|said| said.alone)
    }

    /// A node that is connected has introduced itself.
    fn has_said(&self, node: NodeId, said: Said) {
        self.said.lock().unwrap().insert(node, said);
        self.changes.send_replace(());
    }

    /// Measures the files that travel between us and another node.
    pub fn traffic_with(&self, node: NodeId) -> Arc<Traffic> {
        self.traffic.lock().unwrap().entry(node).or_default().clone()
    }

    /// Whether the files of a job are travelling between us and any other node.
    pub fn files_are_travelling(&self) -> bool {
        self.traffic.lock().unwrap().values().any(|traffic| traffic.is_busy())
    }

    /// The cards through which others could wake this machine. Inside Windows there
    /// are none, because the real ones belong to Windows.
    pub fn wired_cards(&self) -> Vec<WiredCard> {
        if windows::is_around_us() { Vec::new() } else { waking::wired_cards(&self.cards) }
    }

    /// Wakes a machine that is asleep. Nobody can know whether it hears.
    pub fn wake(&self, waking: Waking) {
        let listens = self.listens;
        tokio::spawn(async move {
            if let Err(error) = waking::wake(&waking.cards, listens).await {
                info!("cannot wake other machines: {error}");
            }
        });
    }

    /// Reports when nodes arrive, leave, or are lent in another way.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }

    /// To be called when the owner has changed the nodes to trust. Without
    /// this, connections would follow a few seconds later.
    pub fn trust_has_changed(&self) {
        self.trust_changed.notify_one();
    }

    pub async fn wait_until_connected(&self, node: NodeId) {
        // This cannot fail, because `self` can still change it.
        let _ = self.changes().wait_for(|()| self.connected().contains(&node)).await;
    }

    pub async fn wait_until_lost(&self, node: NodeId) {
        let _ = self.changes().wait_for(|()| !self.connected().contains(&node)).await;
    }

    /// Whether we and a node have lost sight of each other after this moment, even if it is
    /// back.
    pub fn was_lost_since(&self, node: NodeId, time: Instant) -> bool {
        self.lost_at.lock().unwrap().get(&node).is_some_and(|lost_at| *lost_at > time)
    }

    /// For how long a node has been out of reach.
    pub fn time_without(&self, node: NodeId) -> Duration {
        let lost_at = self.lost_at.lock().unwrap().get(&node).copied();
        lost_at
            .filter(|_| !self.connected().contains(&node))
            .map_or(Duration::ZERO, |at| at.elapsed())
    }

    /// Whether it was another node that left when we lost sight of it, and not this one, as
    /// far as we can tell. If this node has started since then, it was us.
    pub fn has_left_us(&self, node: NodeId) -> bool {
        let Some(lost_at) = self.lost_at.lock().unwrap().get(&node).copied() else { return false };
        let before = lost_at.checked_sub(self.longest_silence + TIME_TO_NOTICE);
        self.presence.was_here_since(before.unwrap_or(lost_at), node)
    }

    /// How long to expect a node that has left us, before going on without it.
    pub fn time_to_come_back(&self) -> Duration {
        4 * self.longest_silence
    }

    /// How long to wait for the others when this node has just started, before going on
    /// without them.
    pub fn time_to_arrive(&self) -> Duration {
        2 * self.longest_silence
    }

    /// Starts a conversation with a node.
    pub async fn talk_to(&self, node: NodeId) -> Result<Conversation> {
        let connection = {
            let connections = self.connections.lock().unwrap();
            // If the other machine has just restarted, the older connections
            // lead nowhere, but we have not noticed yet.
            let newest = connections.iter().rev().find(|other| other.remote_id() == node);
            newest.cloned().ok_or(NotConnected)?
        };
        let (to, from) = connection.open_bi().await?;
        Ok(Conversation::new(from, to, self.traffic_with(node)))
    }

    /// Says goodbye to everyone, so that they do not have to wait to notice. After this,
    /// nothing of what we were saying reaches them any more.
    pub fn say_goodbye(&self) {
        for connection in self.connections.lock().unwrap().iter() {
            connection.close(LEAVING, b"this node is stopping");
        }
    }

    /// Returns when the others have heard our goodbye, or had the time to.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    /// Connects to a node that we trust. Returns nothing if that node does not
    /// trust us in return.
    async fn connect(&self, other: &TrustedNode) -> Result<Option<Connection>> {
        let addresses = self.addresses_of(other).into_iter().map(TransportAddr::Ip);
        let address = EndpointAddr::from_parts(other.id, addresses);
        let connection = self.endpoint.connect(address, PROTOCOL).await?;
        // The other node looks us up, and opens a stream if it trusts us.
        match connection.accept_uni().await {
            Ok(_) => Ok(Some(connection)),
            Err(ConnectionError::ApplicationClosed(reason)) if reason.error_code == NOT_TRUSTED => {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Where to look for a node: what it announces, and what our owner told us.
    fn addresses_of(&self, other: &TrustedNode) -> Vec<SocketAddr> {
        let announced = self.neighbours.list().remove(&other.id);
        let mut addresses = announced.map_or_else(Vec::new, |neighbour| neighbour.addresses);
        addresses.extend(other.address);
        addresses
    }

    async fn accept(&self, incoming: Incoming, node: &Node) -> Result<Connection> {
        let connection = incoming.await?;
        let other = connection.remote_id();
        if !node.ledger.trusted_nodes()?.iter().any(|trusted| trusted.id == other) {
            connection.close(NOT_TRUSTED, b"not trusted");
            if self.asking.add(other) {
                info!(
                    "{} asks to share its machine with yours: see \"mulo peers\"",
                    fingerprint(other)
                );
            }
            bail!("{} is not trusted", fingerprint(other));
        }
        let mut welcome = connection.open_uni().await?;
        welcome.write_all(b"welcome").await?;
        welcome.finish()?;
        Ok(connection)
    }

    fn add(&self, connection: Connection, name: &str) {
        let other = connection.remote_id();
        if self.connected().contains(&other) {
            // It would not come again if it had not lost us in the meantime. This computer
            // may have slept, and the connection from before still looks as if it worked.
            self.lost_at.lock().unwrap().insert(other, Instant::now());
        } else {
            info!("connected to {name}");
        }
        self.connections.lock().unwrap().push(connection);
        self.problems.lock().unwrap().remove(&other);
        self.changes.send_replace(());
    }

    fn remove(&self, connection: &Connection, name: &str) {
        let is_another = |other: &Connection| other.stable_id() != connection.stable_id();
        let other = connection.remote_id();
        // It may be coming back at this very moment. What it says then must not be forgotten,
        // so it cannot arrive before we are done here.
        let mut connections = self.connections.lock().unwrap();
        connections.retain(is_another);
        if connections.iter().all(|connection| connection.remote_id() != other) {
            info!("{name} is gone");
            self.lost_at.lock().unwrap().insert(other, Instant::now());
            // When it comes back, it may have been updated.
            self.said.lock().unwrap().remove(&other);
        }
        drop(connections);
        self.changes.send_replace(());
    }

    /// Closes the connections with nodes that are not among the trusted ones.
    fn close_untrusted(&self, trusted: &[TrustedNode]) {
        for connection in self.connections.lock().unwrap().iter() {
            if !trusted.iter().any(|node| node.id == connection.remote_id()) {
                connection.close(NOT_TRUSTED, b"no longer trusted");
            }
        }
    }
}

/// Keeps this node connected with those it trusts, and serves their requests,
/// until the network is closed.
pub async fn run(node: Arc<Node>) -> Result<()> {
    for known in node.ledger.trusted_nodes()? {
        node.network.traffic_with(known.id).learn(known.line);
    }
    tokio::select! {
        result = keep_connected(&node) => result,
        () = accept_connections(&node) => Ok(()),
    }
}

async fn accept_connections(node: &Arc<Node>) {
    while let Some(incoming) = node.network.endpoint.accept().await {
        let node = node.clone();
        tokio::spawn(async move {
            match node.network.accept(incoming, &node).await {
                Ok(connection) => serve(node, connection).await,
                Err(error) => debug!("refused a connection: {error:#}"),
            }
        });
    }
}

/// Regularly tries to reach the trusted nodes that are missing.
async fn keep_connected(node: &Arc<Node>) -> Result<()> {
    loop {
        let trusted = node.ledger.trusted_nodes()?;
        node.network.close_untrusted(&trusted);
        node.errands.keep_only_those_of(&trusted).await;
        node.jobs.keepers.keep_only(&trusted)?;

        for other in &trusted {
            node.network.presence.look(other.id, node.network.addresses_of(other));
        }

        let connected = node.network.connected();
        let missing = trusted.into_iter().filter(|other| {
            !connected.contains(&other.id) && !node.network.addresses_of(other).is_empty()
        });
        join_all(missing.map(|other| try_to_reach(node, other))).await;

        tokio::select! {
            () = tokio::time::sleep(TIME_BETWEEN_ATTEMPTS) => {}
            () = node.network.trust_changed.notified() => {}
        }
    }
}

async fn try_to_reach(node: &Arc<Node>, other: TrustedNode) {
    let attempt = tokio::time::timeout(TIME_TO_CONNECT, node.network.connect(&other)).await;
    let problem = match attempt {
        Ok(Ok(Some(connection))) => {
            tokio::spawn(serve(node.clone(), connection));
            return;
        }
        Ok(Ok(None)) => Problem::NotTrusted,
        Ok(Err(error)) if means_another_version(&error) => Problem::Incompatible,
        // The errors around the first one only repeat what it says.
        Ok(Err(error)) => Problem::Other(error.root_cause().to_string()),
        Err(_) => Problem::Other("it does not answer".into()),
    };
    node.network.problems.lock().unwrap().insert(other.id, problem);
}

/// Whether a node has refused to connect because it speaks another protocol.
fn means_another_version(error: &anyhow::Error) -> bool {
    let refusal = TransportErrorCode::crypto(NO_COMMON_PROTOCOL);
    match error.root_cause().downcast_ref() {
        Some(ConnectionError::ConnectionClosed(reason)) => reason.error_code == refusal,
        _ => false,
    }
}

/// Whether a conversation has ended because the other node closed the connection
/// on purpose: it is stopping, or no longer trusts us.
pub fn means_goodbye(error: &anyhow::Error) -> bool {
    matches!(error.root_cause().downcast_ref(), Some(ConnectionError::ApplicationClosed(_)))
}

/// Whether a conversation has broken off because the other node is out of reach. It has
/// not said that it no longer wants what the conversation was about.
pub fn is_out_of_reach(error: &anyhow::Error) -> bool {
    match error.root_cause().downcast_ref() {
        Some(ConnectionError::ApplicationClosed(reason)) => reason.error_code != NOT_TRUSTED,
        Some(_) => true,
        None => error.is::<NotConnected>(),
    }
}

/// Does all that there is to do with another node, until the connection ends.
async fn serve(node: Arc<Node>, connection: Connection) {
    let other = connection.remote_id();
    node.network.add(connection.clone(), &node.name_of(other));
    let (read, ..) = tokio::join!(
        receipts::read_theirs(&node, &connection),
        introductions::tell_ours(&node, &connection),
        introductions::learn_theirs(&node, &connection),
        unwanted::tell_ours(&node, &connection),
        answer_all(&node, &connection),
    );
    if let Err(error) = read {
        debug!("stopped reading the receipts of {}: {error:#}", node.name_of(other));
    }
    node.network.remove(&connection, &node.name_of(other));
}

/// Answers the conversations that the other node starts, until the connection
/// ends.
async fn answer_all(node: &Arc<Node>, connection: &Connection) {
    let other = connection.remote_id();
    while let Ok((to, from)) = connection.accept_bi().await {
        let node = node.clone();
        let conversation = Conversation::new(from, to, node.network.traffic_with(other));
        tokio::spawn(async move {
            if let Err(error) = answer(&node, other, conversation).await {
                info!("could not do what {} asked for: {error:#}", node.name_of(other));
            }
        });
    }
}

/// Does what the other node asks for in a conversation that it has started.
pub async fn answer(node: &Arc<Node>, other: NodeId, mut conversation: Conversation) -> Result<()> {
    match conversation.hear().await? {
        Message::AskForTurn(needs) => worker::serve(node, other, needs, conversation).await,
        Message::ShowReceipts { after } => receipts::show_ours(node, after, conversation).await,
        Message::DescribeMachine => statistics::describe_ours(node, conversation).await,
        Message::TestLine => line::serve(node, other, conversation).await,
        Message::AskForOffer(needs) => offers::show_ours(node, other, &needs, conversation).await,
        Message::LeaveErrand(unit) => entrusting::receive(node, other, *unit, conversation).await,
        Message::ShowErrands => unwanted::hear_theirs(node, other, conversation).await,
        Message::Collect { job, from } => {
            collecting::give(node, other, &job, from, conversation).await
        }
        _ => bail!("it said something out of place"),
    }
}

/// The beginning of a node's key: short enough for a person to compare, but
/// making another key that starts the same way would take thousands of years.
pub fn fingerprint(node: NodeId) -> String {
    let start = &node.to_string()[..16];
    let groups: Vec<&str> = (0..4).map(|group| &start[group * 4..group * 4 + 4]).collect();
    groups.join("-")
}

/// Finds a node from its whole key, or from its fingerprint if it is one of
/// those that we `know`.
pub fn find(text: &str, know: impl IntoIterator<Item = NodeId>) -> Result<NodeId> {
    if let Ok(node) = text.parse() {
        return Ok(node);
    }
    let start = text.replace('-', "").to_lowercase();
    ensure!(start.len() >= 16, "\"{text}\" is too short: write the whole fingerprint");
    know.into_iter()
        .find(|node| node.to_string().starts_with(&start))
        .with_context(|| format!("no node with the fingerprint {text} is around"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_is_found_from_its_fingerprint_or_its_whole_key() {
        let [node, other] = [7, 8].map(|seed| SecretKey::from_bytes(&[seed; 32]).public());
        let fingerprint = fingerprint(node);
        assert_eq!(fingerprint.len(), 19);
        assert_eq!(find(&fingerprint, [other, node]).unwrap(), node);
        assert_eq!(find(&fingerprint.to_uppercase(), [other, node]).unwrap(), node);
        assert_eq!(find(&node.to_string(), []).unwrap(), node);
        assert!(find(&fingerprint, [other]).is_err());
    }

    #[test]
    fn part_of_a_fingerprint_is_refused_because_it_could_be_imitated() {
        let node = SecretKey::from_bytes(&[7; 32]).public();
        assert!(find(&fingerprint(node)[..9], [node]).is_err());
    }
}
