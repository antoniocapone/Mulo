//! Decides who may use the page.
//!
//! Many others can reach a port of this computer: the web sites that our owner
//! visits, through the browser, and whoever else has an account here. So the
//! page works only for whoever has its key, and only in programs that our owner
//! started. If Linux runs inside Windows, it does not know who started the
//! programs there, so for them the key has to be enough.
//!
//! `mulo open` cannot hand the key to the browser, because addresses stay in
//! the history. It hands over a code, which the page exchanges for the key. A
//! code works once, and not for long.

use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::fs::MetadataExt;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use axum::serve::Listener;
use iroh::SecretKey;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;
use tracing::warn;

use crate::windows;

/// Enough for a browser to start.
const LIFE_OF_A_CODE: Duration = Duration::from_secs(60);
/// The number of the user that administers a Linux.
const ROOT: u32 = 0;

pub struct Access {
    key: blake3::Hash,
    /// The codes that nobody has used yet, and when they were made.
    codes: Mutex<HashMap<String, Instant>>,
}

impl Access {
    /// The key depends on the node's identity, and nobody can guess either from
    /// the other. It never changes, so a page that is open keeps working when
    /// the node starts again.
    pub fn new(identity: &SecretKey) -> Access {
        let key = blake3::derive_key("mulo 2026-12-24 key of the page", &identity.to_bytes());
        Access { key: key.into(), codes: Mutex::default() }
    }

    pub fn new_code(&self) -> String {
        let code = format!("{:032x}", rand::random::<u128>());
        self.codes.lock().unwrap().insert(code.clone(), Instant::now());
        code
    }

    /// Exchanges a code for the key, unless it is too old, used or made up.
    pub fn redeem(&self, code: &str) -> Option<String> {
        let mut codes = self.codes.lock().unwrap();
        codes.retain(|_, made| made.elapsed() < LIFE_OF_A_CODE);
        codes.remove(code).map(|_| self.key.to_string())
    }

    pub fn is_key(&self, text: &str) -> bool {
        blake3::Hash::from_hex(text).is_ok_and(|key| key == self.key)
    }
}

/// Accepts connections from this computer, and only from the programs that our
/// owner started.
pub struct OwnerOnly(TcpListener);

impl OwnerOnly {
    pub async fn listen(port: u16) -> Result<OwnerOnly> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await;
        let advice = || format!("cannot use the TCP port {port}: choose another with --port");
        Ok(OwnerOnly(listener.with_context(advice)?))
    }
}

impl Listener for OwnerOnly {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        loop {
            let (connection, other) = Listener::accept(&mut self.0).await;
            match belongs_to_our_owner(&connection) {
                Ok(true) => return (connection, other),
                Ok(false) => warn!("another user of this computer tried to open the page"),
                Err(error) => warn!("refused to open the page: {error:#}"),
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

fn belongs_to_our_owner(connection: &TcpStream) -> Result<bool> {
    let (SocketAddr::V4(ours), SocketAddr::V4(theirs)) =
        (connection.local_addr()?, connection.peer_addr()?)
    else {
        bail!("the page is only for this computer");
    };
    ensure!(theirs.ip().is_loopback(), "the page is only for this computer");
    let connections = fs::read_to_string("/proc/net/tcp")?;
    let user = user_behind(&connections, theirs, ours);
    let our_owner = fs::metadata("/proc/self")?.uid();
    is_welcome(user, our_owner, windows::is_around_us())
}

/// Whether a program of this user may open the page. The user is missing if the
/// system does not know whose program it is.
fn is_welcome(user: Option<u32>, our_owner: u32, windows_is_around: bool) -> Result<bool> {
    match user {
        // If Linux shares the network of Windows, it knows nobody there.
        None if windows_is_around => Ok(true),
        // If not, a program of root repeats to us what it hears in Windows.
        Some(ROOT) if windows_is_around => Ok(true),
        Some(user) => Ok(user == our_owner),
        None => bail!("the system does not say who is connecting"),
    }
}

/// Finds who owns one side of a connection in the system's list of all
/// connections. A line has the addresses of the two sides in its second and
/// third column, and the number of the user in the eighth.
fn user_behind(connections: &str, side: SocketAddrV4, other_side: SocketAddrV4) -> Option<u32> {
    let (side, other_side) = (as_the_system_writes(side), as_the_system_writes(other_side));
    connections.lines().find_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let is_it = columns.get(1..3)? == [&side, &other_side];
        is_it.then(|| columns.get(7)?.parse().ok())?
    })
}

/// 127.0.0.1:80 is `0100007F:0050` on most processors: the four bytes of the
/// address are read as a single number.
fn as_the_system_writes(address: SocketAddrV4) -> String {
    let number = u32::from_ne_bytes(address.ip().octets());
    format!("{number:08X}:{:04X}", address.port())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access() -> Access {
        Access::new(&SecretKey::from_bytes(&[7; 32]))
    }

    #[tokio::test]
    async fn a_code_gives_the_key_only_once() {
        let access = access();
        let code = access.new_code();
        let key = access.redeem(&code).unwrap();
        assert!(access.is_key(&key));
        assert_eq!(access.redeem(&code), None);
        assert_eq!(access.redeem("0123"), None);
        assert!(!access.is_key(&code) && !access.is_key(""));
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_code_is_worth_nothing() {
        let access = access();
        let code = access.new_code();
        tokio::time::sleep(LIFE_OF_A_CODE).await;
        assert_eq!(access.redeem(&code), None);
    }

    #[test]
    fn each_node_has_a_key_that_never_changes() {
        let another = Access::new(&SecretKey::from_bytes(&[8; 32]));
        assert!(access().key == self::access().key);
        assert!(access().key != another.key);
    }

    #[tokio::test]
    async fn the_system_says_who_is_at_the_other_side() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _browser = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (connection, _) = listener.accept().await.unwrap();
        assert!(belongs_to_our_owner(&connection).unwrap());
    }

    #[test]
    fn another_user_is_recognised() {
        let connections = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when \
                           retrnsmt   uid  timeout inode\n\
            0: 0100007F:B9F0 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1000 0 1\n\
            1: 0100007F:D431 0100007F:B9F0 01 00000000:00000000 00:00000000 00000000  1001 0 1\n";
        let [page, browser] =
            [47600, 54321].map(|port| SocketAddrV4::new([127, 0, 0, 1].into(), port));
        if cfg!(target_endian = "little") {
            assert_eq!(user_behind(connections, browser, page), Some(1001));
            assert_eq!(user_behind(connections, page, browser), Some(1000));
        }
        assert_eq!(user_behind("", browser, page), None);
    }

    #[test]
    fn only_programs_of_our_owner_are_welcome() {
        let is_welcome = |user| is_welcome(user, 1000, false).unwrap_or(false);
        assert!(is_welcome(Some(1000)));
        assert!(!is_welcome(Some(1001)) && !is_welcome(Some(ROOT)) && !is_welcome(None));
    }

    #[test]
    fn programs_of_windows_are_welcome_too() {
        let is_welcome = |user| is_welcome(user, 1000, true).unwrap();
        assert!(is_welcome(Some(1000)) && is_welcome(Some(ROOT)) && is_welcome(None));
        // This one is in Linux.
        assert!(!is_welcome(Some(1001)));
    }
}
