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
    let mut opener = Command::new("xdg-open")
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
