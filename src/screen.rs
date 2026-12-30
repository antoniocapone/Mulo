//! What a program shows while it runs, as a terminal would.
//!
//! A worker has a screen for every unit, and tells its requester what changes there. The
//! requester copies this on a screen of its own, for whoever watches the job. The program
//! never waits for a reader: one who is too slow misses the oldest lines, and gets to know
//! how many they were.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use crate::last_lines::{LastLines, MOST_LINES};
use crate::pen::{MOST_ROWS, Pen};
use crate::quantity::count;
use crate::text::{coloured, printable};

/// A progress bar seems to move without a pause even if we look at it only this often.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_millis(200);
/// So many new lines cannot wait for the next look, or there would soon be no room for them.
const MANY_LINES: usize = MOST_LINES / 2;
/// A program may describe a large network in thousands of lines, but one that never stops
/// must not keep a whole network busy. So after this many looks there has to be a pause.
const MOST_LOOKS_IN_A_ROW: u32 = 20;

/// No program prints so many lines before a reader looks again.
const MOST_LOST: usize = 1_000_000_000;

/// All copies are the same screen.
#[derive(Clone)]
pub struct Screen {
    /// Tells it from all others, such as the one that a job had before the node has started
    /// again.
    pub id: u32,
    contents: watch::Sender<Contents>,
}

#[derive(Default)]
struct Contents {
    /// Those that have ended.
    lines: LastLines,
    /// Those that the program can still change, such as progress bars. They come last.
    unfinished: Vec<String>,
}

/// What is new on a screen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Update {
    /// How many lines are missing before these, because there were too many.
    #[serde(default)]
    pub lost: usize,
    pub lines: Vec<String>,
    /// All those that the program can still change. They replace the ones of before.
    #[serde(default)]
    pub unfinished: Vec<String>,
}

/// Reads a screen at its own pace.
pub struct Reader {
    changes: watch::Receiver<Contents>,
    /// How many lines it has read.
    seen: usize,
    /// It does not look again before this, unless there are many new lines.
    next_look: Instant,
    looks_in_a_row: u32,
    /// With this here, there is always someone who could still write.
    _screen: Screen,
}

/// Writes on a screen what a program prints. It has two outputs. A progress bar usually
/// goes to one of them, and all other lines to the other. With a pen for each, those lines
/// do not end up in the middle of the bar.
pub struct Writer {
    screen: Screen,
    output: Pen,
    errors: Pen,
}

/// A line of ours, among those of a program.
pub fn note(text: &str) -> String {
    format!("\x1b[2m── {text} ──\x1b[0m")
}

impl Default for Screen {
    fn default() -> Screen {
        Screen { id: rand::random(), contents: watch::Sender::default() }
    }
}

impl Screen {
    /// Adds some lines that have ended. The others replace those that had not.
    pub fn show(&self, ended: Vec<String>, unfinished: Vec<String>) {
        self.contents.send_if_modified(|contents| {
            let changes = !ended.is_empty() || contents.unfinished != unfinished;
            ended.into_iter().for_each(|line| contents.lines.add(line));
            contents.unfinished = unfinished;
            changes
        });
    }

    /// Shows what is new on the screen of another machine.
    pub fn copy(&self, update: &Update) {
        if update.lost > 0 {
            self.contents.send_modify(|contents| contents.lines.skip(update.lost));
        }
        self.show(update.lines.clone(), update.unfinished.clone());
    }

    /// Nobody goes on writing the lines that have not ended, so they stay as they are.
    pub fn end_lines(&self) {
        let unfinished = self.contents.borrow().unfinished.clone();
        self.show(unfinished, Vec::new());
    }

    /// What is new for someone who has seen this many lines. Also returns how many they have
    /// seen after that.
    pub fn after(&self, seen: usize) -> (Update, usize) {
        self.contents.borrow().after(seen)
    }

    /// Reads the screen from the first line that is still there.
    pub fn read(&self) -> Reader {
        let mut changes = self.contents.subscribe();
        if self.after(0).0 != Update::default() {
            // For this reader, what is there already is new.
            changes.mark_changed();
        }
        let next_look = Instant::now();
        Reader { changes, seen: 0, next_look, looks_in_a_row: 0, _screen: self.clone() }
    }

    /// The last things that the program said, without colours.
    pub fn last_lines(&self, most: usize) -> Vec<String> {
        let contents = self.contents.borrow();
        let lines = contents.lines.iter().rev().map(|line| printable(line));
        let mut lines: Vec<String> = lines.filter(|line| !line.is_empty()).take(most).collect();
        lines.reverse();
        lines
    }
}

impl Contents {
    fn after(&self, seen: usize) -> (Update, usize) {
        let (lost, lines) = self.lines.after(seen);
        let update =
            Update { lost, lines: lines.cloned().collect(), unfinished: self.unfinished.clone() };
        (update, self.lines.count())
    }
}

impl Update {
    /// The same, as if it came from a machine that may be anyone's.
    pub fn made_safe(&self) -> Update {
        let clean = |lines: &[String], most| {
            lines.iter().take(most).map(|line| coloured(line)).collect::<Vec<_>>()
        };
        let (lines, unfinished) =
            (clean(&self.lines, MOST_LINES), clean(&self.unfinished, 2 * MOST_ROWS));
        Update { lost: self.lost.min(MOST_LOST), lines, unfinished }
    }

    /// The same without so many lines, for someone who has seen them before.
    pub fn without_first(mut self, lines: usize) -> Update {
        let lost = self.lost.min(lines);
        self.lost -= lost;
        self.lines.drain(..(lines - lost).min(self.lines.len()));
        self
    }

    /// Its lines, after a word about those that are missing.
    pub fn lines_with_gap(&self) -> impl Iterator<Item = String> {
        let lines = |lost: usize| count(lost as u64, "line");
        let gap = (self.lost > 0).then(|| note(&format!("{} missing here", lines(self.lost))));
        gap.into_iter().chain(self.lines.iter().cloned())
    }
}

impl Reader {
    /// Waits until there is something new, and returns it. If this is dropped before the
    /// end, nothing is lost.
    pub async fn next(&mut self) -> Update {
        let enough = self.seen + MANY_LINES;
        // This one only waits. What it sees still counts as new for the other.
        let mut changes = self.changes.clone();
        tokio::select! {
            () = sleep_until(self.next_look) => self.looks_in_a_row = 0,
            _ = changes.wait_for(|contents| contents.lines.count() >= enough),
                if self.looks_in_a_row < MOST_LOOKS_IN_A_ROW => self.looks_in_a_row += 1,
        }
        self.changes.changed().await.expect("someone can still write");
        self.next_look = Instant::now() + TIME_BETWEEN_LOOKS;
        self.look()
    }

    /// What is new at this moment, if anything is.
    pub fn rest(&mut self) -> Option<Update> {
        let is_new = self.changes.has_changed().expect("someone can still write");
        is_new.then(|| self.look())
    }

    fn look(&mut self) -> Update {
        let (update, seen) = self.changes.borrow_and_update().after(self.seen);
        self.seen = seen;
        update
    }
}

impl Writer {
    pub fn on(screen: Screen) -> Writer {
        Writer { screen, output: Pen::default(), errors: Pen::default() }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        let ended = self.output.write(bytes);
        self.show(ended);
    }

    pub fn write_error(&mut self, bytes: &[u8]) {
        let ended = self.errors.write(bytes);
        self.show(ended);
    }

    /// To be called once the program has ended.
    pub fn end(self) {
        self.screen.end_lines();
    }

    fn show(&self, ended: Vec<String>) {
        self.screen.show(ended, [self.output.unfinished(), self.errors.unfinished()].concat());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| line.to_string()).collect()
    }

    fn update(ended: &[&str], unfinished: &[&str]) -> Update {
        Update { lost: 0, lines: lines(ended), unfinished: lines(unfinished) }
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_reads_sees_everything_once() {
        let screen = Screen::default();
        let mut early = screen.read();
        assert_eq!(early.rest(), None);
        screen.show(lines(&["one"]), lines(&["10%"]));
        let mut late = screen.read();
        assert_eq!(early.next().await, update(&["one"], &["10%"]));
        assert_eq!(late.next().await, update(&["one"], &["10%"]));

        screen.show(lines(&[]), lines(&["20%"]));
        assert_eq!(early.next().await, update(&[], &["20%"]));
        screen.show(lines(&["two"]), lines(&["20%"]));
        screen.end_lines();
        for reader in [&mut early, &mut late] {
            assert_eq!(reader.rest().unwrap().unfinished, lines(&[]));
            assert_eq!(reader.rest(), None);
        }
        assert_eq!(screen.after(1), (update(&["two", "20%"], &[]), 3));
        // Whoever asks for what is not there yet gets nothing.
        assert_eq!(screen.after(99), (update(&[], &[]), 3));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_that_is_too_slow_gets_to_know_how_much_it_has_missed() {
        let screen = Screen::default();
        let mut reader = screen.read();
        screen.show(lines(&["first"]), Vec::new());
        assert_eq!(reader.next().await.lines, ["first"]);
        let many = 3 * MOST_LINES;
        (0..many).for_each(|number| screen.show(vec![number.to_string()], Vec::new()));
        let update = reader.next().await;
        assert_eq!((update.lost, update.lines.len()), (2 * MOST_LINES, MOST_LINES));
        assert_eq!(update.lines[0], (2 * MOST_LINES).to_string());
        let shown: Vec<_> = update.lines_with_gap().take(2).collect();
        assert_eq!(shown, [note("2000 lines missing here"), "2000".into()]);

        // Whoever watches this on another machine has missed them too, and maybe some more.
        let elsewhere = Screen::default();
        elsewhere.show(lines(&["title"]), Vec::new());
        elsewhere.copy(&update);
        let (copy, seen) = elsewhere.after(0);
        assert_eq!((copy.lost, copy.lines.len()), (2 * MOST_LINES + 1, MOST_LINES));
        elsewhere.show(lines(&["last"]), Vec::new());
        assert_eq!(elsewhere.after(seen).0.lines, ["last"]);
    }

    #[test]
    fn whoever_comes_back_does_not_see_the_same_lines_again() {
        let all = Update { lost: 2, lines: lines(&["three", "four"]), unfinished: lines(&["5%"]) };
        assert_eq!(all.clone().without_first(0), all);
        assert_eq!(all.clone().without_first(1).lost, 1);
        assert_eq!(all.clone().without_first(2), update(&["three", "four"], &["5%"]));
        assert_eq!(all.clone().without_first(3), update(&["four"], &["5%"]));
        assert_eq!(all.without_first(9), update(&[], &["5%"]), "a bar is always worth a look");
    }

    /// A program may change its progress bar thousands of times a second.
    #[tokio::test(start_paused = true)]
    async fn a_reader_looks_only_a_few_times_a_second() {
        let screen = Screen::default();
        let mut reader = screen.read();
        let draw = async {
            for step in 0..1000 {
                screen.show(Vec::new(), vec![format!("{step}")]);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let mut looks = 0;
        let read = async {
            while reader.next().await.unfinished != ["999"] {
                looks += 1;
            }
        };
        tokio::join!(draw, read);
        assert!((4..=6).contains(&looks), "{looks}");
    }

    /// Prints a hundred lines at once, again and again. In the meantime someone reads them.
    /// Returns how many times they have looked, and how many lines they have missed.
    async fn read_while_someone_prints(lines: usize, pause: Duration) -> (usize, usize) {
        let screen = Screen::default();
        let mut reader = screen.read();
        let print = async {
            for number in 0..lines {
                screen.show(vec![number.to_string()], Vec::new());
                if number % 100 == 99 {
                    tokio::time::sleep(pause).await;
                }
            }
        };
        let (mut looks, mut lost, mut read) = (0, 0, 0);
        let follow = async {
            while lost + read < lines {
                let update = reader.next().await;
                (looks, lost, read) = (looks + 1, lost + update.lost, read + update.lines.len());
            }
        };
        tokio::join!(print, follow);
        (looks, lost)
    }

    #[tokio::test(start_paused = true)]
    async fn a_program_may_print_thousands_of_lines_at_once() {
        let (_, lost) = read_while_someone_prints(5000, Duration::from_micros(10)).await;
        assert_eq!(lost, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_program_that_never_stops_printing_does_not_keep_everybody_busy() {
        // This takes two seconds.
        let (looks, lost) = read_while_someone_prints(200_000, Duration::from_millis(1)).await;
        let most = 10 * (MOST_LOOKS_IN_A_ROW as usize + 1);
        assert!(looks <= most && lost > 0, "{looks} looks, {lost} lost");
    }

    #[test]
    fn other_lines_do_not_break_a_progress_bar() {
        let screen = Screen::default();
        let mut writer = Writer::on(screen.clone());
        writer.write_error("\r 10%|█   |".as_bytes());
        writer.write(b"loss 0.5\nloss ");
        assert_eq!(screen.after(0).0, update(&["loss 0.5"], &["loss", " 10%|█   |"]));
        writer.write_error("\r 20%|██  |".as_bytes());
        writer.write(b"0.4\n");
        assert_eq!(screen.after(1).0, update(&["loss 0.4"], &[" 20%|██  |"]));
        writer.end();
        assert_eq!(screen.after(2).0, update(&[" 20%|██  |"], &[]));
    }

    #[test]
    fn the_last_words_of_a_program_are_quoted_without_colours() {
        let screen = Screen::default();
        screen.show(lines(&["one", "\x1b[31mtwo\x1b[0m", "", "three"]), Vec::new());
        assert_eq!(screen.last_lines(2), ["two", "three"]);
        assert_eq!(screen.last_lines(9), ["one", "two", "three"]);
    }

    /// A worker can send whatever it likes.
    #[test]
    fn an_update_of_someone_else_loses_all_that_could_do_harm() {
        let mut absurd = update(&["\x1b[31mred\x1b[2J"], &["\x1b]0;title\x07 5%"]);
        assert_eq!(absurd.made_safe(), update(&["\x1b[31mred"], &["]0;title 5%"]));
        absurd.unfinished = vec![String::new(); 1_000_000];
        absurd.lines = vec![String::new(); 1_000_000];
        absurd.lost = usize::MAX;
        let safe = absurd.made_safe();
        assert!(safe.lines.len() <= MOST_LINES && safe.unfinished.len() <= 2 * MOST_ROWS);
        let screen = Screen::default();
        (0..3).for_each(|_| screen.copy(&safe));
        assert_eq!(screen.after(0).0.lost, 3 * MOST_LOST + 2 * MOST_LINES);
    }
}
