//! Wakes a computer that is asleep, if its owner lets others do so.
//!
//! While a computer sleeps, its network card may go on listening for one message,
//! which everybody calls the magic packet. It holds the address of that card. So a
//! node tells this address to those that its owner trusts, and they remember it,
//! because later they could no longer ask.
//!
//! This is as old as Wake-on-LAN, and needs a cable. The owner also has to set up
//! the card and the firmware of the computer, as `docs/share.md` explains.

use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::time::sleep;

use crate::quantity::Hours;

/// Linux has a folder here for every network card.
pub const CARDS: &str = "/sys/class/net";
/// Here it says which machines are at the other end of each card.
const ROUTES: &str = "/proc/net/route";
/// Cards listen on every port. By custom, this is one that nobody answers.
const PORT: u16 = 9;
/// Nobody says whether a message has arrived, and now and then one is lost.
const TIMES: u32 = 3;
const TIME_BETWEEN_TIMES: Duration = Duration::from_millis(200);

/// All that others have to know to wake a machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Waking {
    pub cards: Vec<CardAddress>,
    /// When its owner lends it. At any other time it is better to let it sleep.
    pub hours: Hours,
}

/// The address that a network card always has, such as `3c:7c:3f:10:ab:01`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CardAddress([u8; 6]);

/// A network card of this machine that has a cable.
#[derive(Debug, PartialEq)]
pub struct WiredCard {
    pub name: String,
    pub address: CardAddress,
    /// Whether Linux leaves it on while the computer sleeps.
    pub can_wake: bool,
}

/// The cards through which others could wake this machine.
pub fn wired_cards(cards: &Path) -> Vec<WiredCard> {
    let look_at = |card: fs::DirEntry| {
        let (name, card) = (card.file_name().to_string_lossy().into_owned(), card.path());
        let read = |file| fs::read_to_string(card.join(file)).unwrap_or_default();
        let is_wireless = card.join("wireless").exists() || card.join("phy80211").exists();
        let has_cable =
            card.join("device").exists() && !is_wireless && read("carrier").trim() == "1";
        let can_wake = read("device/power/wakeup").trim() == "enabled";
        let address = read("address").trim().parse().ok().filter(|_| has_cable)?;
        Some(WiredCard { name, address, can_wake })
    };
    let entries = fs::read_dir(cards).into_iter().flatten().flatten();
    let mut found: Vec<WiredCard> = entries.filter_map(look_at).collect();
    found.sort_by(|one, other| one.name.cmp(&other.name));
    found
}

/// Wakes the machine with these cards, if it is asleep on one of our networks. In
/// tests, the message goes to the only place where someone `listens`.
pub async fn wake(cards: &[CardAddress], listens: Option<SocketAddr>) -> io::Result<()> {
    let places = listens.map_or_else(everybody_around, |place| vec![place]);
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    socket.set_broadcast(true)?;
    for _ in 0..TIMES {
        for card in cards {
            for place in &places {
                // If one of our networks is down, it may be on another.
                let _ = socket.send_to(&magic_packet(*card), place).await;
            }
        }
        sleep(TIME_BETWEEN_TIMES).await;
    }
    Ok(())
}

/// The only thing that the card of a sleeping computer understands.
fn magic_packet(CardAddress(card): CardAddress) -> Vec<u8> {
    [[0xff; 6].as_slice(), &card.repeat(16)].concat()
}

/// The addresses that reach all machines of each network we are on.
fn everybody_around() -> Vec<SocketAddr> {
    let routes = fs::read_to_string(ROUTES).unwrap_or_default();
    let addresses = broadcasts(&routes, |card| is_real(&Path::new(CARDS).join(card)));
    addresses.into_iter().map(|address| (address, PORT).into()).collect()
}

/// Finds the last address of every network that begins right at one of our cards,
/// such as 192.168.0.255. It belongs to all machines there. Programs make cards
/// too, for example for a VPN. Those lead far away, where nobody should hear this.
fn broadcasts(routes: &str, is_real: impl Fn(&str) -> bool) -> Vec<Ipv4Addr> {
    let network = |line: &str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let address = |field: usize| {
            let number = u32::from_str_radix(fields.get(field)?, 16).ok()?;
            // Linux writes them backwards.
            Some(u32::from_be_bytes(number.to_le_bytes()))
        };
        let (start, gateway, mask) = (address(1)?, address(2)?, address(7)?);
        let has_others = mask != 0 && mask < u32::MAX - 1;
        (gateway == 0 && has_others && is_real(fields[0])).then(|| (start | !mask).into())
    };
    routes.lines().filter_map(network).collect()
}

/// Whether a card is a thing that one can touch, or leads to one, as a bridge does.
fn is_real(card: &Path) -> bool {
    let is_below = |entry: &fs::DirEntry| entry.file_name().to_string_lossy().starts_with("lower_");
    let below = fs::read_dir(card).into_iter().flatten().flatten().filter(is_below);
    card.join("device").exists() || below.into_iter().any(|entry| is_real(&entry.path()))
}

impl FromStr for CardAddress {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<CardAddress> {
        let bytes = text.split(':').map(|byte| u8::from_str_radix(byte, 16).ok());
        let bytes = bytes.collect::<Option<Vec<u8>>>().and_then(|bytes| bytes.try_into().ok());
        bytes.map(CardAddress).context("this is not the address of a network card")
    }
}

impl TryFrom<String> for CardAddress {
    type Error = anyhow::Error;
    fn try_from(text: String) -> Result<CardAddress> {
        text.parse()
    }
}

impl From<CardAddress> for String {
    fn from(CardAddress(bytes): CardAddress) -> String {
        bytes.map(|byte| format!("{byte:02x}")).join(":")
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    const ADDRESS: &str = "3c:7c:3f:10:ab:01";

    /// Describes some network cards as Linux does. Each has a name and these files.
    fn cards(all: &[(&str, &[(&str, &str)])]) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (name, files) in all {
            for (file, content) in *files {
                let file = folder.path().join(name).join(file);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, format!("{content}\n")).unwrap();
            }
        }
        folder
    }

    #[test]
    fn only_a_card_with_a_cable_can_wake_a_computer() {
        let wired: &[_] =
            &[("address", ADDRESS), ("carrier", "1"), ("device/power/wakeup", "enabled")];
        let folder = cards(&[
            ("enp3s0", wired),
            (
                "enp4s0",
                &[("address", ADDRESS), ("carrier", "0"), ("device/power/wakeup", "enabled")],
            ),
            ("wlan0", &[wired, &[("wireless/status", "1")]].concat()),
            ("docker0", &[("address", ADDRESS), ("carrier", "1")]),
            ("lo", &[("address", "00:00:00:00:00:00"), ("carrier", "1")]),
        ]);
        let expected = |can_wake| {
            vec![WiredCard { name: "enp3s0".into(), address: ADDRESS.parse().unwrap(), can_wake }]
        };
        assert_eq!(wired_cards(folder.path()), expected(true));
        fs::write(folder.path().join("enp3s0/device/power/wakeup"), "disabled").unwrap();
        assert_eq!(wired_cards(folder.path()), expected(false));
        assert!(wired_cards(Path::new("/nowhere")).is_empty());
    }

    /// A VPN has a card too, and what we send there leaves the house.
    #[test]
    fn only_the_machines_of_our_own_networks_hear_it() {
        let routes = "\
Iface Destination Gateway  Flags RefCnt Use Metric Mask     MTU Window IRTT
wlan0 00000000    0100A8C0 0003  0      0   600    00000000 0   0      0
wlan0 0000A8C0    00000000 0001  0      0   600    00FFFFFF 0   0      0
wlan0 0100A8C0    00000000 0005  0      0   50     FFFFFFFF 0   0      0
ppp0  001CE18F    00000000 0001  0      0   0      00FFFFFF 0   0      0
br0   0000090A    00000000 0001  0      0   0      0000FFFF 0   0      0
br0   0001090A    0100090A 0003  0      0   0      00FFFFFF 0   0      0
nonsense";
        let expected: [Ipv4Addr; 2] = [[192, 168, 0, 255].into(), [10, 9, 255, 255].into()];
        assert_eq!(broadcasts(routes, |card| card != "ppp0"), expected);
        assert!(broadcasts("", |_| true).is_empty());
    }

    #[test]
    fn a_bridge_is_as_real_as_the_card_below_it() {
        let folder = cards(&[
            ("enp3s0", &[("device/power/wakeup", "enabled")]),
            ("br0", &[("carrier", "1")]),
            ("veth1", &[("carrier", "1")]),
            ("docker0", &[("carrier", "1")]),
        ]);
        let card = |name: &str| folder.path().join(name);
        symlink(card("enp3s0"), card("br0/lower_enp3s0")).unwrap();
        symlink(card("veth1"), card("docker0/lower_veth1")).unwrap();
        let real = ["enp3s0", "br0", "veth1", "docker0"].map(|name| is_real(&card(name)));
        assert_eq!(real, [true, true, false, false]);
    }

    #[tokio::test]
    async fn the_message_names_the_card_as_all_cards_expect() {
        let someone = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let card: CardAddress = ADDRESS.parse().unwrap();
        wake(&[card], Some(someone.local_addr().unwrap())).await.unwrap();
        let mut heard = [0; 200];
        for _ in 0..TIMES {
            assert_eq!(someone.recv(&mut heard).await.unwrap(), 102);
            assert_eq!(heard[..6], [0xff; 6]);
            assert_eq!(heard[6..102], [0x3c, 0x7c, 0x3f, 0x10, 0xab, 0x01].repeat(16));
        }
    }

    #[test]
    fn the_address_of_a_card_is_written_as_linux_does() {
        assert_eq!(String::from(ADDRESS.parse::<CardAddress>().unwrap()), ADDRESS);
        for wrong in ["", "3c:7c:3f:10:ab", "3c:7c:3f:10:ab:01:02", "3c:7c:3f:10:ab:zz"] {
            assert!(wrong.parse::<CardAddress>().is_err(), "{wrong}");
        }
    }
}
