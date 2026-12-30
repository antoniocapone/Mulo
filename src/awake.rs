//! Keeps the computer awake while it works.
//!
//! A computer that goes to sleep leaves its work halfway. So as long as there is
//! some, it does not fall asleep because nobody touches it, and if the work is
//! for our owner, not even because they close the lid. What they ask for, such as
//! Suspend in a menu, always works. On its battery, the computer does as usual.
//!
//! A job that another machine can do to its end by itself is no reason to stay awake.

use std::fs;
use std::io::{self, PipeWriter};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep};

use crate::leaving;
use crate::node::Node;

/// Once the lid is closed, the screen must lock soon.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(1);
/// One job often follows another. In between, the computer stays awake.
const TIME_FOR_MORE_WORK: Duration = Duration::from_secs(60);
/// Linux has a folder here for the lid of a laptop.
const LIDS: &str = "/proc/acpi/button/lid";
/// The desktops that can be asked to stay awake: the service that each of them
/// offers, and the program that asks.
const DESKTOPS: [(&str, &[&str]); 2] = [
    (
        "org.gnome.SessionManager",
        &[
            "gnome-session-inhibit",
            "--app-id=mulo",
            "--reason=a job is running",
            "--inhibit=suspend",
        ],
    ),
    ("org.freedesktop.PowerManagement.Inhibit", &["kde-inhibit", "--power"]),
];

/// When the computer has worked for the last time, as far as we know.
#[derive(Default)]
struct LastWork {
    for_us: Option<Instant>,
    for_others: Option<Instant>,
}

/// Keeps one thing from putting the computer to sleep.
struct Guard {
    /// The program that does this, and what it has to know.
    program: Vec<&'static str>,
    /// Whether it is worth running while we only work for others.
    also_for_others: bool,
    /// The program runs until this is closed. Missing while it is not needed.
    pipe: Option<io::Result<PipeWriter>>,
}

/// Keeps the computer awake whenever there is work, for as long as the node runs.
pub async fn watch(node: &Node) {
    let mut last_work = LastWork::default();
    let mut guards = Vec::new();
    let mut was_closed = false;
    loop {
        last_work.look_at(node);
        // In a bag, a computer that stays awake gets hot and empties its battery.
        let is_plugged_in = !node.queue.is_unplugged();
        let for_us = is_plugged_in && is_recent(last_work.for_us);
        let for_others = is_plugged_in && is_recent(last_work.for_others);
        if !for_us && !for_others {
            guards.clear();
        } else if guards.is_empty() {
            guards = guards_for(&services_of_the_desktop().await, Path::new(LIDS).exists());
        }
        for guard in &mut guards {
            guard.run_if(for_us || for_others && guard.also_for_others);
        }

        let is_closed = is_lid_closed(Path::new(LIDS));
        if for_us && is_closed && !was_closed {
            lock_screen().await;
        }
        was_closed = is_closed;
        sleep(TIME_BETWEEN_LOOKS).await;
    }
}

impl LastWork {
    fn look_at(&mut self, node: &Node) {
        if needs_us(node) {
            self.for_us = Some(Instant::now());
        }
        if node.queue.is_used_by_others() {
            self.for_others = Some(Instant::now());
        }
    }
}

/// Whether a job of our owner would stop if this computer fell asleep.
pub fn needs_us(node: &Node) -> bool {
    let jobs = node.jobs.list();
    jobs.iter().any(|job| !job.has_ended() && !leaving::can_do_without_us(node, job))
}

fn is_recent(work: Option<Instant>) -> bool {
    work.is_some_and(|time| time.elapsed() < TIME_FOR_MORE_WORK)
}

/// What this computer needs to stay awake.
fn guards_for(services: &[String], has_lid: bool) -> Vec<Guard> {
    let is_here = |service: &str| services.iter().any(|name| name == service);
    let desktop = DESKTOPS.iter().find(|(service, _)| is_here(service));
    let mut guards = vec![match desktop {
        Some((_, program)) => Guard::new(program.to_vec(), true),
        // This also keeps the screen on and unlocked, which is too much to ask
        // for the work of others.
        None => Guard::new(with_systemd("--what=idle"), false),
    }];
    if has_lid {
        guards.push(Guard::new(with_systemd("--what=handle-lid-switch"), false));
    }
    guards
}

fn with_systemd(what: &'static str) -> Vec<&'static str> {
    vec!["systemd-inhibit", what, "--who=Mulo", "--why=a job is running", "--mode=block"]
}

impl Guard {
    fn new(program: Vec<&'static str>, also_for_others: bool) -> Guard {
        Guard { program, also_for_others, pipe: None }
    }

    /// Starts or stops the program. Where it is not installed there is no other
    /// way, so it is not worth telling anyone.
    fn run_if(&mut self, is_needed: bool) {
        if !is_needed {
            self.pipe = None;
        } else if self.pipe.is_none() {
            self.pipe = Some(self.start().map(|(_, pipe)| pipe));
        }
    }

    /// The program lasts as long as a command that it runs. Here this is "cat",
    /// which reads from a pipe until we close the other end. That also happens
    /// when a node is killed, so it never leaves the computer awake.
    fn start(&self) -> io::Result<(Child, PipeWriter)> {
        let (reader, pipe) = io::pipe()?;
        let program = Command::new(self.program[0])
            .args(&self.program[1..])
            // Not from its input, because "kde-inhibit" gives it another one.
            .args(["sh", "-c", "cat <&1"])
            .stdin(Stdio::null())
            .stdout(reader)
            .stderr(Stdio::null())
            .spawn()?;
        Ok((program, pipe))
    }
}

/// What the desktop of our owner offers to other programs, by name.
async fn services_of_the_desktop() -> Vec<String> {
    let list = ["--user", "list", "--acquired", "--no-legend"];
    let answer = Command::new("busctl").args(list).output().await;
    let answer = answer.map(|answer| answer.stdout).unwrap_or_default();
    let lines = String::from_utf8_lossy(&answer);
    lines.lines().filter_map(|line| Some(line.split_whitespace().next()?.to_owned())).collect()
}

fn is_lid_closed(lids: &Path) -> bool {
    let mut folders = fs::read_dir(lids).into_iter().flatten().flatten();
    folders.any(|lid| {
        let state = fs::read_to_string(lid.path().join("state")).unwrap_or_default();
        state.contains("closed")
    })
}

/// Desktops lock the screen before the computer goes to sleep. Now that it stays
/// awake, we have to ask. With another screen attached, whoever closes the lid may
/// go on working there.
async fn lock_screen() {
    let ask = |what: &[&str]| Command::new("loginctl").args(what).output();
    let docked = ask(&["show-session", "--property=Docked", "--value"]).await;
    if docked.is_ok_and(|answer| answer.stdout.trim_ascii() == b"no") {
        let _ = ask(&["lock-session", "auto"]).await;
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use tokio::time::{advance, timeout};

    use super::*;

    /// The programs that would run, and whether they also do for others.
    fn programs_with(services: &[&str], has_lid: bool) -> Vec<(String, bool)> {
        let services: Vec<String> = services.iter().map(ToString::to_string).collect();
        let show = |guard: &Guard| (guard.program.join(" "), guard.also_for_others);
        guards_for(&services, has_lid).iter().map(show).collect()
    }

    #[test]
    fn the_screen_can_still_lock_where_the_desktop_can_be_asked() {
        for (service, program) in [
            ("org.gnome.SessionManager", "gnome-session-inhibit"),
            ("org.freedesktop.PowerManagement.Inhibit", "kde-inhibit"),
        ] {
            let programs = programs_with(&["org.freedesktop.Notifications", service], false);
            assert_eq!(programs.len(), 1);
            assert!(programs[0].0.starts_with(program), "{programs:?}");
            assert!(!programs[0].0.contains("idle"), "{programs:?}");
        }
    }

    #[test]
    fn work_for_others_never_changes_what_the_lid_does_nor_keeps_the_screen_on() {
        for services in [&[][..], &["org.gnome.SessionManager"]] {
            for (program, also_for_others) in programs_with(services, true) {
                let is_ours_only =
                    program.contains("handle-lid-switch") || program.contains("idle");
                assert_eq!(also_for_others, !is_ours_only, "{program}");
            }
        }
    }

    #[test]
    fn what_the_owner_asks_for_is_never_refused() {
        for (program, _) in programs_with(&[], true) {
            let what = program.split(' ').find_map(|word| word.strip_prefix("--what=")).unwrap();
            // With "sleep", systemd would also refuse it to our owner.
            assert!(["idle", "handle-lid-switch"].contains(&what), "{program}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_computer_stays_awake_between_one_job_and_the_next() {
        let work = Some(Instant::now());
        advance(TIME_FOR_MORE_WORK / 2).await;
        assert!(is_recent(work));
        advance(TIME_FOR_MORE_WORK / 2).await;
        assert!(!is_recent(work));
        assert!(!is_recent(None));
    }

    #[tokio::test]
    async fn a_guard_starts_once_and_goes_on_until_it_is_no_longer_needed() {
        let mut guard = Guard::new(vec!["env"], true);
        let pipe =
            |guard: &Guard| guard.pipe.as_ref().map(|pipe| pipe.as_ref().unwrap().as_raw_fd());
        guard.run_if(true);
        let first = pipe(&guard);
        guard.run_if(true);
        assert_eq!(pipe(&guard), first);
        guard.run_if(false);
        assert_eq!(pipe(&guard), None);
    }

    #[tokio::test]
    async fn not_even_a_node_that_is_killed_leaves_the_computer_awake() {
        // Like the program of KDE, this gives the command an input of its own. It
        // never ends.
        let guard = Guard::new(vec!["sh", "-c", "\"$@\" < /dev/zero", "sh"], true);
        let (mut program, pipe) = guard.start().unwrap();
        sleep(Duration::from_millis(100)).await;
        assert!(program.try_wait().unwrap().is_none());
        // This is all that the program notices when we are killed.
        drop(pipe);
        timeout(Duration::from_secs(10), program.wait()).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_program_that_is_not_installed_is_tried_only_once() {
        let mut guard = Guard::new(vec!["mulo-has-no-such-program"], true);
        guard.run_if(true);
        assert!(guard.pipe.as_ref().unwrap().is_err());
    }

    #[test]
    fn linux_says_whether_the_lid_is_closed() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!is_lid_closed(folder.path()));
        fs::create_dir(folder.path().join("LID0")).unwrap();
        for (state, is_closed) in [("open", false), ("closed", true)] {
            let text = format!("state:      {state}\n");
            fs::write(folder.path().join("LID0/state"), text).unwrap();
            assert_eq!(is_lid_closed(folder.path()), is_closed);
        }
        assert!(!is_lid_closed(Path::new("/nowhere")));
    }
}
