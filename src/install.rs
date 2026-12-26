//! Puts Mulo among the programs of this computer: it appears in the menu, and
//! its node runs whenever the owner is logged in.
//!
//! All this takes is three small files in the owner's folder. `mulo uninstall`
//! removes them, but not what the node remembers.

use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

use crate::control;
use crate::windows;

/// Where the files go, inside the owner's folder.
const SERVICE: &str = ".config/systemd/user/mulo.service";
const MENU_ENTRY: &str = ".local/share/applications/mulo.desktop";
const ICON: &str = ".local/share/icons/hicolor/scalable/apps/mulo.svg";

/// Installs this very program, for the node that lives in this folder, and
/// starts the node. If it was installed already, this version takes its place.
pub async fn install(node: &Path, port: u16) -> Result<()> {
    ensure!(
        !windows::is_around_us(),
        "this does not work inside Windows, which stops Linux when nobody has a terminal open: \
         run \"mulo start\" in one, and leave it running"
    );
    let owner = owner_folder()?;
    let (program, icon) = (std::env::current_exe()?, owner.join(ICON));
    let files = [
        (SERVICE, service(plain(&program)?, plain(node)?, port)),
        (MENU_ENTRY, menu_entry(plain(&program)?, plain(node)?, plain(&icon)?)),
        (ICON, include_str!("../page/icon.svg").to_owned()),
    ];

    // Without systemd, this fails before anything is written.
    systemctl(&["daemon-reload"])?;
    if owner.join(SERVICE).exists() {
        systemctl(&["stop", "mulo"])?;
    }
    ensure!(
        !control::node_is_running(node).await,
        "the node is running in a terminal: stop it there with Ctrl-C, and try again"
    );
    for (place, text) in files {
        let path = owner.join(place);
        fs::create_dir_all(path.parent().context("every file is in a folder")?)?;
        fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "mulo"])?;
    start_node()
}

/// Stops the node that lives in this folder, and removes the files.
pub fn uninstall(node: &Path) -> Result<()> {
    ensure!(is_installed(node), "the node in {} is not installed", node.display());
    let owner = owner_folder()?;
    systemctl(&["disable", "--now", "mulo"])?;
    for place in [SERVICE, MENU_ENTRY, ICON] {
        let path = owner.join(place);
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    systemctl(&["daemon-reload"])?;
    Ok(())
}

/// Whether the node that lives in this folder is installed.
pub fn is_installed(node: &Path) -> bool {
    let service = owner_folder().and_then(|owner| Ok(fs::read_to_string(owner.join(SERVICE))?));
    service.is_ok_and(|text| text.contains(&format!("\"{}\"", node.display())))
}

/// Starts the node that is installed, and waits until it is ready.
pub fn start_node() -> Result<()> {
    if systemctl(&["start", "mulo"]).is_ok() {
        return Ok(());
    }
    let reason = systemctl(&["show", "mulo", "--property=StatusText", "--value"])?;
    bail!(
        "the node cannot start: {}\nTo see more, run \"journalctl --user --unit mulo\"",
        reason.trim()
    );
}

/// What a node lets systemd know, if it was systemd that started it.
pub enum News<'a> {
    Ready,
    Failed(&'a anyhow::Error),
}

pub fn tell_systemd(news: News) {
    let Some(listener) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let news = match news {
        News::Ready => "READY=1".to_owned(),
        News::Failed(reason) => format!("STATUS={reason:#}"),
    };
    let sent = UnixDatagram::unbound().and_then(|us| us.send_to(news.as_bytes(), listener));
    if let Err(error) = sent {
        warn!("cannot tell systemd how the node is going: {error}");
    }
}

fn service(program: &str, node: &str, port: u16) -> String {
    format!(
        r#"[Unit]
Description=Mulo, which shares computing power with the machines around

[Service]
Type=notify
ExecStart="{program}" --home "{node}" start --port {port}
# What the node needs, such as Docker, may start after it.
Restart=on-failure
RestartSec=30

[Install]
WantedBy=default.target
"#
    )
}

fn menu_entry(program: &str, node: &str, icon: &str) -> String {
    format!(
        r#"[Desktop Entry]
Type=Application
Name=Mulo
Comment=Share computing power for neural networks
Exec="{program}" --home "{node}" open
Icon={icon}
Categories=Network;P2P;
"#
    )
}

/// The path as it is written in these files, where some characters have a
/// meaning of their own.
fn plain(path: &Path) -> Result<&str> {
    let has_a_meaning = |letter: char| letter.is_control() || "\"\\$`%".contains(letter);
    let text = path.to_str().filter(|text| !text.contains(has_a_meaning));
    text.with_context(|| {
        format!("cannot install with this path, because of its unusual characters: {path:?}")
    })
}

fn owner_folder() -> Result<PathBuf> {
    std::env::home_dir().context("cannot find your home folder")
}

fn systemctl(arguments: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(arguments)
        .output()
        .context("cannot find systemd, which starts the node")?;
    let complaint = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "systemd says: {}", complaint.trim());
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_and_the_service_use_the_same_program_and_node() {
        let (program, node) = ("/home/ada/my programs/mulo", "/home/ada/.local/share/mulo");
        let command = r#"="/home/ada/my programs/mulo" --home "/home/ada/.local/share/mulo" "#;
        assert!(service(program, node, 47600).contains(&format!("ExecStart{command}start")));
        assert!(menu_entry(program, node, "/icon.svg").contains(&format!("Exec{command}open")));
    }

    #[test]
    fn paths_that_would_be_misunderstood_are_refused() {
        assert!(plain(Path::new("/home/ada/my programs/mulo")).is_ok());
        for path in ["/home/ada/100%/mulo", "/home/$ada/mulo", "/home/ada\"/mulo", "/a\nb"] {
            assert!(plain(Path::new(path)).is_err(), "{path}");
        }
    }
}
