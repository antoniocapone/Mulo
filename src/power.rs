//! Whether this machine runs on its battery.
//!
//! Work for others would empty the battery of a laptop within an hour or two. So
//! the queue hears from here when our owner unplugs it and when they plug it in
//! again, and lends the machine as they have chosen for each case.

use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Local;

use crate::queue::Queue;

/// Linux has a folder here for every source of power.
const SOURCES: &str = "/sys/class/power_supply";
const TIME_BETWEEN_LOOKS: Duration = Duration::from_secs(5);

/// A source of power, in the words of Linux.
struct Source {
    /// Such as `Battery` or `Mains`.
    kind: String,
    /// `1` if it is plugged in. A battery does not have this.
    online: String,
    /// Whether a battery is `Charging`, `Discharging`, `Full` or something else.
    status: String,
    /// `Device` for the battery of a mouse, or of anything else but the machine.
    scope: String,
}

pub fn has_battery() -> bool {
    sources_in(Path::new(SOURCES)).iter().any(Source::is_our_battery)
}

/// Tells the queue whenever the machine is unplugged or plugged in again, for as
/// long as the node runs.
pub async fn watch(queue: &Queue) {
    let mut unplugged_at = None;
    loop {
        let before = unplugged_at;
        let is_unplugged = are_only_a_battery(&sources_in(Path::new(SOURCES)));
        unplugged_at = is_unplugged.then(|| before.unwrap_or_else(Local::now));
        if unplugged_at != before {
            queue.set_unplugged_at(unplugged_at);
        }
        tokio::time::sleep(TIME_BETWEEN_LOOKS).await;
    }
}

/// Whether the battery is all that keeps the machine running. If a weak charger
/// is not enough and the battery helps it, the machine still is plugged in.
fn are_only_a_battery(sources: &[Source]) -> bool {
    let is_plugged_in = sources.iter().any(|source| source.kind == "Mains" && source.online == "1");
    let is_used_up = |source: &Source| source.is_our_battery() && source.status == "Discharging";
    !is_plugged_in && sources.iter().any(is_used_up)
}

fn sources_in(folder: &Path) -> Vec<Source> {
    let read = |source: &Path| {
        let read = |name| fs::read_to_string(source.join(name)).unwrap_or_default().trim().into();
        let (kind, online, status, scope) =
            (read("type"), read("online"), read("status"), read("scope"));
        Source { kind, online, status, scope }
    };
    // Without this folder, as inside some virtual machines, there is no battery.
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| read(&entry.path())).collect()
}

impl Source {
    fn is_our_battery(&self) -> bool {
        self.kind == "Battery" && self.scope != "Device"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Linux says of a machine whose sources of power have these files.
    fn sources(all: &[&[(&str, &str)]]) -> Vec<Source> {
        let folder = tempfile::tempdir().unwrap();
        for (number, files) in all.iter().enumerate() {
            let source = folder.path().join(number.to_string());
            fs::create_dir(&source).unwrap();
            for (name, text) in *files {
                fs::write(source.join(name), format!("{text}\n")).unwrap();
            }
        }
        sources_in(folder.path())
    }

    fn battery(status: &str) -> [(&str, &str); 2] {
        [("type", "Battery"), ("status", status)]
    }

    const PLUGGED_IN: &[(&str, &str)] = &[("type", "Mains"), ("online", "1")];
    const UNPLUGGED: &[(&str, &str)] = &[("type", "Mains"), ("online", "0")];
    const MOUSE: &[(&str, &str)] =
        &[("type", "Battery"), ("status", "Discharging"), ("scope", "Device")];

    #[test]
    fn a_laptop_runs_on_its_battery_only_when_it_is_unplugged() {
        assert!(are_only_a_battery(&sources(&[UNPLUGGED, &battery("Discharging")])));
        // Some laptops say nothing about their charger.
        assert!(are_only_a_battery(&sources(&[&battery("Discharging")])));
        for status in ["Charging", "Not charging", "Full", "Unknown"] {
            assert!(!are_only_a_battery(&sources(&[&battery(status)])), "{status}");
        }
        let with_a_weak_charger = sources(&[PLUGGED_IN, &battery("Discharging")]);
        assert!(!are_only_a_battery(&with_a_weak_charger));
    }

    #[test]
    fn a_computer_without_a_battery_never_runs_on_one() {
        for sources in [sources(&[]), sources(&[MOUSE]), sources(&[PLUGGED_IN, MOUSE])] {
            assert!(!are_only_a_battery(&sources));
            assert!(!sources.iter().any(Source::is_our_battery));
        }
        assert!(sources(&[PLUGGED_IN, &battery("Full")]).iter().any(Source::is_our_battery));
        assert!(sources_in(Path::new("/nowhere")).is_empty());
    }
}
