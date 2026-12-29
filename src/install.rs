//! Puts Mulo among the programs of this computer: it appears in the menu, and
//! its node runs whenever the owner is logged in.
//!
//! All this takes is three small files in the owner's folder. `mulo uninstall`
//! removes them, but neither the program nor what the node remembers.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use tracing::warn;

use crate::control;
use crate::prepare;
use crate::windows;

/// Where the files go, inside the owner's folder.
const SERVICE: &str = ".config/systemd/user/mulo.service";
const MENU_ENTRY: &str = ".local/share/applications/mulo.desktop";
const ICON: &str = ".local/share/icons/hicolor/scalable/apps/mulo.svg";
/// Where most systems look for the programs of a single person.
const PROGRAM: &str = ".local/bin/mulo";

/// Installs this very program, for the node that lives in this folder, and
/// starts the node. If it was installed already, this version takes its place.
/// Returns where the program is from now on.
pub async fn install(node: &Path, port: u16) -> Result<PathBuf> {
    ensure!(
        !windows::is_around_us(),
        "this does not work inside Windows, which stops Linux when nobody has a terminal open: \
         run \"mulo start\" in one, and leave it running"
    );
    let owner = owner_folder()?;
    let this = std::env::current_exe()?;
    let program = place_for(&this, &owner, &std::env::var_os("PATH").unwrap_or_default());
    let icon = owner.join(ICON);
    let files = [
        (SERVICE, service(plain(&program)?, plain(node)?, port)),
        (MENU_ENTRY, menu_entry(plain(&program)?, plain(node)?, plain(&icon)?)),
        (ICON, include_str!("../page/icon.svg").to_owned()),
    ];

    // Without systemd, this fails before anything is written.
    systemctl(&["daemon-reload"])?;
    prepare::build_image_if_missing().await?;
    if owner.join(SERVICE).exists() {
        stop_node()?;
    }
    check_that_no_terminal_runs(node).await?;
    if program != this {
        copy_program(&this, &program)?;
    }
    for (place, text) in files {
        let path = owner.join(place);
        fs::create_dir_all(path.parent().context("every file is in a folder")?)?;
        fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "mulo"])?;
    start_node()?;
    Ok(program)
}

/// Stops the node that lives in this folder, and removes the files. Returns
/// where the program is, because that one stays.
pub fn uninstall(node: &Path) -> Result<PathBuf> {
    ensure!(is_installed(node), "the node in {} is not installed", node.display());
    let owner = owner_folder()?;
    let service = fs::read_to_string(owner.join(SERVICE))?;
    let program = program_in(&service).context("the service does not say what it runs")?;
    systemctl(&["disable", "--now", "mulo"])?;
    for place in [SERVICE, MENU_ENTRY, ICON] {
        let path = owner.join(place);
        if path.exists() {
            fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        }
    }
    systemctl(&["daemon-reload"])?;
    Ok(program.into())
}

/// Where a program has to be, for this owner to find it by its name. If it is
/// in none of the folders of the PATH, it probably comes from a package that was
/// just unpacked, which will be deleted sooner or later.
fn place_for(program: &Path, owner: &Path, path: &OsStr) -> PathBuf {
    let place = owner.join(PROGRAM);
    let folders = std::env::split_paths(path).chain(place.parent().map(Path::to_owned));
    // Any of them may be a link to another folder.
    let mut folders = folders.filter_map(|folder| folder.canonicalize().ok());
    let is_found = folders.any(|folder| program.parent() == Some(&folder));
    if is_found { program.to_owned() } else { place }
}

/// The old program may still be running. Then nobody can write in it, but another
/// one can take its place.
fn copy_program(from: &Path, to: &Path) -> Result<()> {
    let new = to.with_extension("new");
    fs::create_dir_all(to.parent().context("every file is in a folder")?)?;
    let copied = fs::copy(from, &new).and_then(|_| fs::rename(&new, to));
    copied.with_context(|| format!("cannot write {}", to.display()))
}

/// Whether the node that lives in this folder is installed.
pub fn is_installed(node: &Path) -> bool {
    let service = owner_folder().and_then(|owner| Ok(fs::read_to_string(owner.join(SERVICE))?));
    service.is_ok_and(|text| text.contains(&format!("\"{}\"", node.display())))
}

/// Fails if this node runs in a terminal, where only its owner can stop it.
pub async fn check_that_no_terminal_runs(node: &Path) -> Result<()> {
    ensure!(
        !control::node_is_running(node).await,
        "the node is running in a terminal: stop it there with Ctrl-C, and try again"
    );
    Ok(())
}

/// Stops the node that is installed, until someone starts it again.
pub fn stop_node() -> Result<()> {
    systemctl(&["stop", "mulo"]).map(drop)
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

/// The program is what a service has between its first quotes.
fn program_in(service: &str) -> Option<&str> {
    service.split('"').nth(1)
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
        .context("this needs systemd, which is not here: run \"mulo start\" instead")?;
    let complaint = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "systemd says: {}", complaint.trim());
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::{io, iter};

    use super::*;

    #[test]
    fn the_menu_and_the_service_use_the_same_program_and_node() {
        let (program, node) = ("/home/ada/my programs/mulo", "/home/ada/.local/share/mulo");
        let command = r#"="/home/ada/my programs/mulo" --home "/home/ada/.local/share/mulo" "#;
        assert!(service(program, node, 47600).contains(&format!("ExecStart{command}start")));
        assert!(menu_entry(program, node, "/icon.svg").contains(&format!("Exec{command}open")));
        assert_eq!(program_in(&service(program, node, 47600)), Some(program));
    }

    #[test]
    fn a_program_stays_where_its_owner_already_finds_it() {
        let folder = tempfile::tempdir().unwrap();
        let programs = folder.path().canonicalize().unwrap();
        let path = std::env::join_paths(["/usr/bin".into(), programs.clone()]).unwrap();
        let program = programs.join("mulo");
        assert_eq!(place_for(&program, Path::new("/home/ada"), &path), program);
    }

    #[test]
    fn a_program_that_was_just_unpacked_goes_among_the_others() {
        let unpacked = Path::new("/home/ada/Downloads/mulo/mulo");
        let place = place_for(unpacked, Path::new("/home/ada"), OsStr::new("/usr/bin"));
        assert_eq!(place, Path::new("/home/ada/.local/bin/mulo"));
    }

    #[test]
    fn a_program_that_is_installed_stays_there_even_if_the_home_is_a_link() {
        let folder = tempfile::tempdir().unwrap();
        let (home, link) = (folder.path().join("home"), folder.path().join("link"));
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let program = home.canonicalize().unwrap().join(PROGRAM);
        assert_eq!(place_for(&program, &link, OsStr::new("/usr/bin")), program);
    }

    #[test]
    fn a_new_version_takes_the_place_of_one_that_is_running() {
        let folder = tempfile::tempdir().unwrap();
        let (new, place) = (folder.path().join("new"), folder.path().join("bin/mulo"));
        copy_program(Path::new("/bin/sh"), &place).unwrap();
        // For an instant, a program that another test starts has the copy open too, and
        // until then nobody can run it.
        let start = || Command::new(&place).stdin(Stdio::piped()).spawn();
        let is_busy = |error: &io::Error| error.kind() == io::ErrorKind::ExecutableFileBusy;
        let mut attempts = iter::repeat_with(start);
        let old = attempts.find(|started| !started.as_ref().is_err_and(is_busy));
        // It runs until it has nothing more to read.
        let mut old = old.unwrap().unwrap();
        fs::write(&new, "the new version").unwrap();
        copy_program(&new, &place).unwrap();
        assert_eq!(fs::read_to_string(&place).unwrap(), "the new version");
        drop(old.stdin.take());
        old.wait().unwrap();
    }

    #[test]
    fn paths_that_would_be_misunderstood_are_refused() {
        assert!(plain(Path::new("/home/ada/my programs/mulo")).is_ok());
        for path in ["/home/ada/100%/mulo", "/home/$ada/mulo", "/home/ada\"/mulo", "/a\nb"] {
            assert!(plain(Path::new(path)).is_err(), "{path}");
        }
    }
}
