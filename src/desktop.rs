//! Shows things on the screen of our owner, in the programs that they prefer.

use std::ffi::OsStr;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::process::Command;
use tokio::time::timeout;

/// If something is wrong, `xdg-open` says so within this time.
const TIME_TO_FAIL: Duration = Duration::from_secs(2);

/// Opens a folder, or the address of a page.
pub async fn open(what: impl AsRef<OsStr>) -> Result<()> {
    let mut opener = opener()
        .arg(what)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // What it opens must stay when we stop, or when the terminal is closed.
        .process_group(0)
        .spawn()
        .context("cannot start the program \"xdg-open\"")?;
    // It may last as long as the program that it opens.
    if let Ok(end) = timeout(TIME_TO_FAIL, opener.wait()).await {
        ensure!(end?.success(), "the desktop does not know how to open this");
    }
    Ok(())
}

/// A node that systemd started cannot open anything by itself. It was there
/// before the desktop, so it does not know which screen to use, and all that it
/// opens would close with it. systemd can do it instead.
fn opener() -> Command {
    if !systemd_started_us() {
        return Command::new("xdg-open");
    }
    let mut systemd = Command::new("systemd-run");
    systemd.args(["--user", "--quiet", "--collect", "--wait", "--property=KillMode=process"]);
    systemd.arg("xdg-open");
    systemd
}

fn systemd_started_us() -> bool {
    std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|process| process == std::process::id().to_string())
}

/// Tells our owner something when there is no terminal to write it in.
pub async fn notify(text: &str) {
    // If even this program is missing, there is no other way to tell.
    let _ = Command::new("notify-send").args(["Mulo", text]).status().await;
}
