//! What the scripts of a job print, for our owner to watch.
//!
//! There is a screen for every unit that runs at the same time as others. When a unit
//! ends, the next one writes below it. So whoever watches a training sees one round after
//! the other, wherever they run.

use anyhow::{Context, Result};
use tokio::sync::watch;

use crate::net::NodeId;
use crate::screen::{Screen, Update, note};

/// All copies are the same terminal.
#[derive(Clone, Default)]
pub struct Terminal(watch::Sender<Vec<Tab>>);

/// One of the screens, and who writes there.
#[derive(Clone)]
pub struct Tab {
    pub screen: Screen,
    /// If no unit is running here now, this is about the last one.
    pub unit: u32,
    pub worker: NodeId,
    pub is_running: bool,
}

/// Lets a unit write on a screen. Once this is dropped, the screen is free for another.
pub struct Place {
    terminal: Terminal,
    /// Which of the screens it is, counting from 0.
    index: usize,
}

impl Terminal {
    /// Finds a screen for a unit that has just started on a worker, and writes this title
    /// there.
    pub fn open(&self, unit: u32, worker: NodeId, title: &str) -> Place {
        let mut index = 0;
        self.0.send_modify(|tabs| {
            index = free_screen(tabs, unit, worker).unwrap_or(tabs.len());
            if index == tabs.len() {
                tabs.push(Tab { screen: Screen::default(), unit, worker, is_running: true });
            }
            let tab = &mut tabs[index];
            (tab.unit, tab.worker, tab.is_running) = (unit, worker, true);
            tab.screen.show(vec![note(title)], Vec::new());
        });
        Place { terminal: self.clone(), index }
    }

    pub fn tabs(&self) -> Vec<Tab> {
        self.0.borrow().clone()
    }

    /// The screen with this number. People count them from 1.
    pub fn find(&self, number: usize) -> Result<Tab> {
        let tabs = self.0.borrow();
        let tab = number.checked_sub(1).and_then(|index| tabs.get(index));
        tab.cloned().with_context(|| match tabs.len() {
            0 => "nothing has run since this node started".into(),
            last => format!("there is no screen {number}: they go from 1 to {last}"),
        })
    }

    /// Waits until a unit has started.
    pub async fn wait_for_a_screen(&self) {
        let mut changes = self.0.subscribe();
        // This cannot fail, because `self` can still write.
        changes.wait_for(|tabs| !tabs.is_empty()).await.unwrap();
    }
}

/// The free screen that suits a unit best. If possible, it goes on below what the same
/// machine has done before.
fn free_screen(tabs: &[Tab], unit: u32, worker: NodeId) -> Option<usize> {
    let free = tabs.iter().enumerate().filter(|(_, tab)| !tab.is_running);
    let best = free.min_by_key(|(_, tab)| (tab.worker != worker, tab.unit != unit));
    best.map(|(index, _)| index)
}

impl Place {
    /// Adds what is new to the screen.
    pub fn show(&self, update: &Update) {
        let tabs = self.terminal.0.borrow();
        tabs[self.index].screen.copy(update);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.terminal.0.send_modify(|tabs| {
            let tab = &mut tabs[self.index];
            // A unit that was stopped may leave a progress bar halfway.
            tab.screen.end_lines();
            tab.is_running = false;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(number: u8) -> NodeId {
        iroh::SecretKey::from_bytes(&[number; 32]).public()
    }

    /// What is on each of the screens.
    fn lines(terminal: &Terminal) -> Vec<Vec<String>> {
        terminal.tabs().iter().map(|tab| tab.screen.after(0).0.lines).collect()
    }

    fn update(ended: &str, unfinished: &str) -> Update {
        Update { lost: 0, lines: vec![ended.into()], unfinished: vec![unfinished.into()] }
    }

    #[test]
    fn a_unit_writes_below_the_one_before() {
        let terminal = Terminal::default();
        let first = terminal.open(0, machine(1), "round 0");
        first.show(&update("loss 0.5", " 10%"));
        assert_eq!(lines(&terminal), [[note("round 0"), "loss 0.5".into()]]);
        assert!(terminal.tabs()[0].is_running);

        // It was stopped, so its progress bar stays where it was.
        drop(first);
        assert!(!terminal.tabs()[0].is_running);
        let second = terminal.open(1, machine(2), "round 1");
        second.show(&update("loss 0.4", " 20%"));
        let expected =
            [note("round 0"), "loss 0.5".into(), " 10%".into(), note("round 1"), "loss 0.4".into()];
        assert_eq!(lines(&terminal), [expected]);
        let [tab] = &terminal.tabs()[..] else { panic!("one screen is enough") };
        assert_eq!((tab.unit, tab.worker, tab.is_running), (1, machine(2), true));
        assert_eq!(tab.screen.after(0).0.unfinished, [" 20%"]);
    }

    #[test]
    fn units_that_run_at_the_same_time_have_a_screen_each() {
        let terminal = Terminal::default();
        let places = [1, 2].map(|number| terminal.open(number, machine(1), "round 0"));
        places[1].show(&update("only here", ""));
        assert_eq!(lines(&terminal).iter().map(Vec::len).collect::<Vec<_>>(), [1, 2]);

        // People count the screens from 1.
        assert_eq!([1, 2].map(|number| terminal.find(number).unwrap().unit), [1, 2]);
        for number in [0, 3] {
            let error = terminal.find(number).err().unwrap().to_string();
            assert_eq!(error, format!("there is no screen {number}: they go from 1 to 2"));
        }
        let error = Terminal::default().find(1).err().unwrap().to_string();
        assert_eq!(error, "nothing has run since this node started");
    }

    #[test]
    fn a_unit_goes_on_where_its_machine_has_written_before() {
        let terminal = Terminal::default();
        let [laptop, pc, tablet] = [1, 2, 3].map(machine);
        drop([terminal.open(0, laptop, ""), terminal.open(1, pc, "")]);
        let on_laptop = terminal.open(1, laptop, "");
        let on_pc = terminal.open(0, pc, "");
        assert_eq!([on_laptop.index, on_pc.index], [0, 1]);

        // A machine that has done nothing yet goes on where this unit was before.
        drop(on_pc);
        let on_tablet = terminal.open(0, tablet, "");
        assert_eq!(on_tablet.index, 1);
        // If someone is writing on the best screen, any other will do.
        drop(on_laptop);
        assert_eq!(terminal.open(5, tablet, "").index, 0);
    }
}
