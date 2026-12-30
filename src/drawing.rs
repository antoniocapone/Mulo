//! Draws in a real terminal what a script prints, for `mulo watch`.
//!
//! Lines that have ended stay, and scroll away like any others. Those that can still
//! change, such as progress bars, are always the last ones, and are written again whenever
//! they do.

use std::io::{self, Write};

use crate::screen::Update;
use crate::text::printable;

/// What comes next has the usual colour, whatever the script has chosen.
const USUAL_COLOUR: &str = "\x1b[0m";
/// From here on, a line that is too long is cut instead of going on below. Otherwise we
/// would not know how far to go back.
const CUT_LINES: &str = "\x1b[?7l";
const DO_NOT_CUT_LINES: &str = "\x1b[?7h";

pub struct Drawing<T> {
    to: T,
    /// Whether someone is looking. If not, this is a file or another program, which only
    /// wants the lines that have ended.
    is_terminal: bool,
    /// How many lines are there that can still change. The cursor is at the end of the last.
    unfinished: usize,
}

impl<T: Write> Drawing<T> {
    pub fn new(to: T, is_terminal: bool) -> Drawing<T> {
        Drawing { to, is_terminal, unfinished: 0 }
    }

    pub fn show(&mut self, update: &Update) -> io::Result<()> {
        let mut text = String::new();
        if self.is_terminal {
            text += &back_to_the_first(self.unfinished);
            for line in update.lines_with_gap() {
                text += &format!("{line}{USUAL_COLOUR}\r\n");
            }
            let unfinished = update.unfinished.join(&format!("{USUAL_COLOUR}\r\n"));
            text += &format!("{CUT_LINES}{unfinished}{USUAL_COLOUR}{DO_NOT_CUT_LINES}");
            self.unfinished = update.unfinished.len();
        } else {
            for line in update.lines_with_gap() {
                text += &format!("{}\n", printable(&line));
            }
        }
        // All at once, so that nobody sees it half drawn.
        self.to.write_all(text.as_bytes())?;
        self.to.flush()
    }

    /// Leaves the terminal ready for whatever comes next.
    pub fn end(mut self) -> io::Result<()> {
        if self.unfinished > 0 {
            writeln!(self.to)?;
        }
        Ok(())
    }
}

/// Goes back to the first line that can change, and deletes all that is from there on.
fn back_to_the_first(unfinished: usize) -> String {
    let up = if unfinished > 1 { format!("\x1b[{}A", unfinished - 1) } else { String::new() };
    format!("{up}\r\x1b[J")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many letters fit in a line of the terminal here.
    const WIDTH: usize = 20;

    fn update(ended: &[&str], unfinished: &[&str]) -> Update {
        let lines = |text: &[&str]| text.iter().map(|line| line.to_string()).collect();
        Update { lost: 0, lines: lines(ended), unfinished: lines(unfinished) }
    }

    /// Draws all this, one after the other. Returns what is written.
    fn draw(updates: &[Update], is_terminal: bool) -> String {
        let mut text = Vec::new();
        let mut drawing = Drawing::new(&mut text, is_terminal);
        updates.iter().for_each(|update| drawing.show(update).unwrap());
        drawing.end().unwrap();
        String::from_utf8(text).unwrap()
    }

    /// What a terminal shows after all this, without colours.
    fn rows_after(mut text: &str) -> Vec<String> {
        let (mut rows, mut row, mut cuts_lines) = (vec![String::new()], 0, false);
        while let Some(letter) = text.chars().next() {
            text = &text[letter.len_utf8()..];
            match letter {
                '\x1b' => {
                    let end = text.find(|letter: char| letter.is_ascii_alphabetic()).unwrap();
                    let (number, what) = (&text[1..end], &text[end..=end]);
                    match what {
                        "A" => row -= number.parse::<usize>().unwrap(),
                        "J" => rows.splice(row.., [String::new()]).for_each(drop),
                        "l" | "h" => cuts_lines = what == "l",
                        _ => {}
                    }
                    text = &text[end + 1..];
                }
                '\n' if row + 1 == rows.len() => {
                    rows.push(String::new());
                    row += 1;
                }
                '\n' => row += 1,
                '\r' => {}
                letter if rows[row].chars().count() < WIDTH => rows[row].push(letter),
                _ if cuts_lines => {}
                letter => {
                    rows.push(letter.into());
                    row += 1;
                }
            }
        }
        rows
    }

    #[test]
    fn a_progress_bar_is_drawn_over_the_one_before() {
        let updates = [
            update(&["\x1b[32mepoch 1"], &["10%"]),
            update(&[], &["20%", "steps 5%"]),
            update(&["loss 0.5"], &["30%", "steps 9%", ""]),
            update(&["loss 0.4"], &["40%", "steps 1%"]),
        ];
        let rows = ["epoch 1", "loss 0.5", "loss 0.4", "40%", "steps 1%", ""];
        assert_eq!(rows_after(&draw(&updates, true)), rows);
    }

    /// If a bar went on below, we would go back only to its second half.
    #[test]
    fn a_progress_bar_that_is_too_long_is_cut() {
        let bar = |percent: &str, length| format!("{percent} {}", "#".repeat(length));
        let updates = ["10%", "20%", "30%"].map(|now| update(&[], &[&bar(now, 2 * WIDTH)]));
        let rows = rows_after(&draw(&updates, true));
        assert_eq!(rows, [bar("30%", WIDTH - 4), String::new()]);

        let line = "a line that has ended can still be read as a whole";
        assert_eq!(rows_after(&draw(&[update(&[line], &[])], true)).concat(), line);
    }

    #[test]
    fn a_file_gets_only_lines_that_have_ended_and_no_colours() {
        let updates = [
            update(&["\x1b[32mepoch 1\x1b[0m"], &["10%"]),
            Update { lost: 7, ..update(&["loss 0.5"], &["20%"]) },
        ];
        let text = "epoch 1\n── 7 lines are missing here ──\nloss 0.5\n";
        assert_eq!(draw(&updates, false), text);
    }
}
