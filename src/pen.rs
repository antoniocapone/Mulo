//! Follows what a program writes, as a terminal does.
//!
//! A program does not only write one line after the other. A progress bar goes back to the
//! beginning of its line and writes it again. If there are several, one inside the other,
//! it also moves up and down between them. This file understands so much. Colours stay,
//! and all the rest is left out, because a program must not take control of whatever shows
//! what it prints.

use std::collections::VecDeque;
use std::mem;

use crate::text::coloured;

/// How many lines a program can change, counting from the last one.
pub const MOST_ROWS: usize = 10;
/// Nobody reads a line that is longer than this, in bytes. A program that never ends its
/// lines must not fill the memory.
const LONGEST_ROW: usize = 10_000;
/// The same for a command, which may contain a text or an address.
const LONGEST_COMMAND: usize = 1000;
/// With this byte a command for the terminal begins, such as "\x1b[A", which means "up".
const ESCAPE: u8 = 0x1b;
const BELL: u8 = 0x07;

/// Writes for a program, on one of its outputs.
pub struct Pen {
    /// The lines that the program can still change, as it wrote them. There is at least one.
    rows: VecDeque<Vec<u8>>,
    /// The one where the pen is now.
    row: usize,
    /// Whether the pen is back at the beginning of its line. Then what comes next replaces
    /// what is there.
    starts_over: bool,
    /// The last lines that have ended, in case the program goes back up to them.
    ended: VecDeque<Vec<u8>>,
    /// The beginning of a command whose end has not arrived yet.
    command: Vec<u8>,
}

impl Default for Pen {
    fn default() -> Pen {
        Pen {
            rows: VecDeque::from([Vec::new()]),
            row: 0,
            starts_over: false,
            ended: VecDeque::new(),
            command: Vec::new(),
        }
    }
}

impl Pen {
    /// Goes on writing. Returns the lines that have ended in the meantime.
    pub fn write(&mut self, bytes: &[u8]) -> Vec<String> {
        bytes.iter().filter_map(|byte| self.add(*byte)).collect()
    }

    /// The lines that the program can still change, such as progress bars.
    pub fn unfinished(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.rows.iter().map(|row| text_of(row)).collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }

    /// Returns a line if it ends with this byte.
    fn add(&mut self, byte: u8) -> Option<String> {
        if byte == b'\n' {
            // No command goes beyond the end of a line, so this one was not meant as such.
            self.command.clear();
            return self.go_down();
        }
        if byte == ESCAPE && self.command.is_empty() {
            self.command.push(byte);
        } else if !self.command.is_empty() {
            self.command.push(byte);
            if is_whole(&self.command) {
                let command = mem::take(&mut self.command);
                self.obey(&command);
            }
        } else if byte == b'\r' {
            self.starts_over = true;
        } else {
            self.put(&[byte]);
        }
        None
    }

    fn put(&mut self, bytes: &[u8]) {
        let row = &mut self.rows[self.row];
        if mem::take(&mut self.starts_over) {
            row.clear();
        }
        if row.len() + bytes.len() <= LONGEST_ROW {
            row.extend(bytes);
        }
    }

    /// Returns the top line, if there has to be a new one at the bottom.
    fn go_down(&mut self) -> Option<String> {
        self.starts_over = true;
        if self.row + 1 < self.rows.len() {
            self.row += 1;
            return None;
        }
        self.rows.push_back(Vec::new());
        let top = self.rows.pop_front()?;
        let line = text_of(&top);
        self.ended.push_back(top);
        if self.ended.len() > MOST_ROWS {
            self.ended.pop_front();
        }
        Some(line)
    }

    fn go_up(&mut self, rows: usize) {
        while self.row < rows && self.rows.len() < MOST_ROWS {
            // From now on the program can change this line again.
            self.rows.push_front(self.ended.pop_back().unwrap_or_default());
            self.row += 1;
        }
        self.row = self.row.saturating_sub(rows);
    }

    /// Does what a command says, if it is one of those that progress bars need.
    fn obey(&mut self, command: &[u8]) {
        let Some((what, number)) = parse(command) else { return };
        match what {
            // A colour, for whatever comes next.
            'm' => self.put(command),
            'A' => self.go_up(number.unwrap_or(1).max(1)),
            'B' => self.row = (self.row + number.unwrap_or(1).max(1)).min(self.rows.len() - 1),
            'G' if number.unwrap_or(1) <= 1 => self.starts_over = true,
            // Delete the rest of the line, or all of it.
            'K' if self.starts_over || number == Some(2) => self.rows[self.row].clear(),
            // Delete all that comes after the pen.
            'J' if self.starts_over && number.unwrap_or(0) == 0 => {
                self.rows.range_mut(self.row..).for_each(Vec::clear);
            }
            _ => {}
        }
    }
}

/// The letter at the end of a command such as "\x1b[2K", and the number before it.
fn parse(command: &[u8]) -> Option<(char, Option<usize>)> {
    let (what, number) = command.strip_prefix(b"\x1b[")?.split_last()?;
    Some((char::from(*what), str::from_utf8(number).ok()?.parse().ok()))
}

/// Whether a command has arrived up to its end.
fn is_whole(command: &[u8]) -> bool {
    let last = command[command.len() - 1];
    let has_ended = match command[1] {
        b'[' => command.len() > 2 && (b'@'..=b'~').contains(&last),
        // These contain a text, such as the title of the window.
        b']' | b'P' | b'X' | b'^' | b'_' => last == BELL || command.ends_with(b"\x1b\\"),
        _ => !(b' '..=b'/').contains(&last),
    };
    has_ended || command.len() > LONGEST_COMMAND
}

fn text_of(row: &[u8]) -> String {
    coloured(&String::from_utf8_lossy(row))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What has ended, and what may still change, after a program has written this.
    fn after(text: &str) -> (Vec<String>, Vec<String>) {
        let mut pen = Pen::default();
        let ended = pen.write(text.as_bytes());
        (ended, pen.unfinished())
    }

    fn lines(text: &[&str]) -> Vec<String> {
        text.iter().map(|line| line.to_string()).collect()
    }

    #[test]
    fn a_line_ends_only_once_the_program_ends_it() {
        assert_eq!(after("loss 0.5\nloss"), (lines(&["loss 0.5"]), lines(&["loss"])));
        assert_eq!(after("one\n\ntwo\r\n"), (lines(&["one", "", "two"]), lines(&[])));

        let mut pen = Pen::default();
        assert!(pen.write(b"it ends without").is_empty());
        assert_eq!(pen.unfinished(), ["it ends without"]);
    }

    #[test]
    fn a_progress_bar_goes_over_its_own_line() {
        // Some go back before they write, and others after.
        assert_eq!(after("\r 10%|█   |\r 20%|██  |").1, [" 20%|██  |"]);
        assert_eq!(after(" 10%|█   |\r 20%|██  |\r").1, [" 20%|██  |"]);
        assert_eq!(after("\r100%|████|\ndone\n"), (lines(&["100%|████|", "done"]), lines(&[])));
        // This is how it deletes itself at the end.
        assert_eq!(after("\r 90%|███ |\r          \r"), (lines(&[]), lines(&[])));
        assert_eq!(after("\r\x1b[K 10% of a long word\r\x1b[K 20%").1, [" 20%"]);
        assert_eq!(after("a long word\r\x1b[K").1, lines(&[]));
    }

    /// This is what tqdm writes for two loops, one inside the other.
    #[test]
    fn bars_inside_others_stay_where_they_are() {
        let inner = |text: &str| format!("\n\r{text}\x1b[A");
        let first_epoch = [inner("steps  50%"), inner("steps 100%")].concat();
        let all = format!("\repochs  0%{first_epoch}\repochs 50%{}", inner("steps  10%"));
        // The first state of the outer one had ended before the inner one was there.
        assert_eq!(after(&all), (lines(&["epochs  0%"]), lines(&["epochs 50%", "steps  10%"])));

        // Whatever is printed later pushes them up and out, once.
        let (ended, rest) = after(&format!("{all}\n\nbye\nbye\n"));
        assert_eq!(ended, ["epochs  0%", "epochs 50%", "steps  10%", "bye"]);
        assert_eq!(rest, ["bye"]);
    }

    #[test]
    fn a_table_that_is_drawn_again_replaces_the_one_before() {
        let table = |loss: &str| format!("epoch 3\nloss {loss}\n");
        let tables = ["0.5", "0.4", "0.3"].map(table).join("\x1b[2A\x1b[J");
        // The first one had ended before the program went back to it.
        let (first, last) = (lines(&["epoch 3", "loss 0.5"]), lines(&["epoch 3", "loss 0.3"]));
        assert_eq!(after(&tables), (first, last));
    }

    #[test]
    fn a_program_may_change_only_one_of_the_lines_above() {
        let (_, lines) = after("reading: 9%\nchecking: 0%\n\x1b[2A\rreading: 100%\x1b[2B");
        assert_eq!(lines, ["reading: 100%", "checking: 0%"]);
    }

    #[test]
    fn a_program_chooses_its_colours_and_nothing_else() {
        let ok = "\x1b[1;32mok\x1b[0m";
        assert_eq!(after(ok).1, [ok]);
        for command in [
            "\x1b[2J",
            "\x1b[5;5H",
            "\x1b]0;a title\x07",
            "\x1b]8;;http://a\x1b\\",
            "\x1bc",
            "\x1b(B",
        ] {
            assert_eq!(after(&format!("lo{command}ss")).1, ["loss"], "{command:?}");
        }
        // It may even be meant for nobody.
        assert_eq!(after("\x1b[12\nloss"), (lines(&[""]), lines(&["loss"])));
    }

    #[test]
    fn it_does_not_matter_how_the_bytes_arrive() {
        let text = "epoch 1\n\r\x1b[1;34m 10%|█▏ |\x1b[0m\n\r inner\x1b[A\r\x1b[2K 20%|██▏|";
        let mut pen = Pen::default();
        let ended: Vec<String> = text.bytes().flat_map(|byte| pen.write(&[byte])).collect();
        assert_eq!((ended, pen.unfinished()), after(text));
        assert_eq!(pen.unfinished(), [" 20%|██▏|", " inner"]);
    }

    #[test]
    fn a_program_that_never_ends_its_line_does_not_fill_the_memory() {
        let mut pen = Pen::default();
        for text in
            ["x".repeat(LONGEST_ROW), "y".into(), "\x1b]".into(), "z".repeat(2 * LONGEST_COMMAND)]
        {
            assert!(pen.write(text.as_bytes()).is_empty());
        }
        assert!(pen.rows[0].len() <= LONGEST_ROW && pen.command.len() <= LONGEST_COMMAND);
        assert_eq!(pen.write(b"\nbye\n")[1], "bye");
        pen.write(b"\x1b[999A");
        assert_eq!((pen.rows.len(), pen.row), (MOST_ROWS, 0));
    }
}
