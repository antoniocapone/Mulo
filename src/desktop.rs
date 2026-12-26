//! Shows things on the screen of our owner, in the programs that they prefer.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::process::Command;
use tokio::time::timeout;

use crate::windows;

/// If something is wrong, `xdg-open` says so within this time.
const TIME_TO_FAIL: Duration = Duration::from_secs(2);

/// Opens a folder, or the address of a page.
pub async fn open(what: &str) -> Result<()> {
    let windows_is_around = windows::is_around_us();
    let mut opener = if windows_is_around {
        windows::opener(what)
    } else if systemd_started_us() {
        ask_systemd_to_open(what)
    } else {
        let mut command = Command::new("xdg-open");
        command.arg(what);
        command
    };
    let program = opener.as_std().get_program().display().to_string();
    let mut opener = opener
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // What it opens must stay when we stop, or when the terminal is closed.
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start the program \"{program}\""))?;
    // It may last as long as the program that it opens.
    if let Ok(end) = timeout(TIME_TO_FAIL, opener.wait()).await {
        // The one of Windows always says that it failed, even if it did not.
        let is_fine = end?.success() || windows_is_around;
        ensure!(is_fine, "the desktop does not know how to open this");
    }
    Ok(())
}

/// A node that systemd started cannot open anything by itself. It was there
/// before the desktop, so it does not know which screen to use, and all that it
/// opens would close with it. systemd can do it instead.
fn ask_systemd_to_open(what: &str) -> Command {
    let mut command = Command::new("systemd-run");
    command.args(["--user", "--quiet", "--collect", "--wait", "--property=KillMode=process"]);
    // systemd takes a dollar for the start of a variable, unless it is doubled.
    command.args(["xdg-open", &what.replace('$', "$$")]);
    command
}

fn systemd_started_us() -> bool {
    std::env::var("SYSTEMD_EXEC_PID").is_ok_and(|process| process == std::process::id().to_string())
}

/// Shows a notification, to an owner who may be doing something else. Some
/// desktops read the text as HTML and others do not, so it must not contain
/// words of others.
pub async fn notify(title: &str, text: &str) {
    // The last one names our entry in the menu of programs. With it, the settings
    // of the desktop can silence Mulo like any other program.
    let from_mulo = ["--app-name=Mulo", "--icon=mulo", "--hint=string:desktop-entry:mulo"];
    let notifier = Command::new("notify-send")
        .args(from_mulo)
        .args(["--", title, text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    // Without this program, or without a desktop, there is no other way to tell.
    let _ = notifier.await;
}
