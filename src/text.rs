//! Makes what others write safe to show.
//!
//! Names, reasons and what programs print come from other machines. Without care,
//! special characters could take control of the terminal, or turn a line around
//! so that it seems to say something else.

use std::iter;

/// How the code of a colour begins, such as "\x1b[32m" for green.
const COLOUR: &str = "\x1b[";
/// Enough to mix any colour for a letter, and another for what is behind it.
const LONGEST_CODE: usize = 50;
/// In letters, without the codes of the colours.
const LONGEST_LINE: usize = 500;
/// More colours than this in a line are left out.
const MOST_COLOURS: usize = 100;
/// More than a unit has to say about why it failed.
const MOST_LINES: usize = 30;
/// The next column of a table begins at a multiple of this.
const WIDTH_OF_A_COLUMN: usize = 8;

/// Prepares a line written by someone else's program to be shown.
pub fn printable(line: &str) -> String {
    let mut text = String::new();
    let mut length = 0;
    for (_, part) in split_at_colours(last_state(line)) {
        add_letters(&mut text, &mut length, part);
    }
    text
}

/// The same, but the program may choose its colours. The codes that say so stay.
pub fn coloured(line: &str) -> String {
    let mut text = String::new();
    let (mut length, mut colours) = (0, 0);
    for (code, part) in split_at_colours(last_state(line)) {
        if is_colour(code) && colours < MOST_COLOURS {
            text.push_str(COLOUR);
            text.push_str(code);
            colours += 1;
        }
        add_letters(&mut text, &mut length, part);
    }
    // Without a letter there is nothing to see.
    if length == 0 { String::new() } else { text }
}

/// The same for a text with several lines.
pub fn printable_lines(text: &str) -> String {
    text.lines().take(MOST_LINES).map(printable).collect::<Vec<_>>().join("\n")
}

/// What our owner is about to read in the terminal. It may quote others in the
/// middle of a sentence, so this looks at everything once more.
pub fn for_the_terminal(text: &str) -> String {
    text.chars().filter(|letter| *letter == '\n' || is_harmless(*letter)).collect()
}

/// Some characters move the cursor, and some change the direction of writing.
fn is_harmless(letter: char) -> bool {
    !letter.is_control() && !matches!(letter, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Progress bars write the same line again and again: only their last state matters.
fn last_state(line: &str) -> &str {
    line.trim_end().rsplit('\r').next().unwrap_or_default()
}

/// Splits a line where its colours change. Each part comes after the code that begins it,
/// which is missing at the beginning of the line.
fn split_at_colours(line: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut parts = line.split(COLOUR);
    let start = parts.next().unwrap_or_default();
    iter::once(("", start)).chain(parts.map(split_code))
}

/// Splits a code, which goes on up to the first letter, from the text after it.
fn split_code(text: &str) -> (&str, &str) {
    let last = text.find(|letter: char| letter.is_ascii_alphabetic());
    text.split_at(last.map_or(text.len(), |last| last + 1))
}

/// Other codes move the cursor, or delete what is there.
fn is_colour(code: &str) -> bool {
    let numbers = code.strip_suffix('m');
    let is_part = |letter: char| letter.is_ascii_digit() || letter == ';' || letter == ':';
    code.len() < LONGEST_CODE && numbers.is_some_and(|numbers| numbers.chars().all(is_part))
}

/// Adds the harmless letters of a part to a line, which has this length so far.
fn add_letters(line: &mut String, length: &mut usize, part: &str) {
    for letter in part.chars() {
        // Without the space, the numbers of a table would become a single one.
        let (letter, times) = match letter {
            '\t' => (' ', WIDTH_OF_A_COLUMN - *length % WIDTH_OF_A_COLUMN),
            letter => (letter, usize::from(is_harmless(letter))),
        };
        let times = times.min(LONGEST_LINE - *length);
        line.extend(iter::repeat_n(letter, times));
        *length += times;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_cannot_take_control_of_the_terminal() {
        assert_eq!(printable("loss 0.5\x1b[2J\x07\n"), "loss 0.5");
        assert_eq!(printable("loss\x1b]0;a title\x07 0.5\n"), "loss]0;a title 0.5");
        assert_eq!(printable("\r 10%\r 20%\n"), " 20%");
        assert_eq!(printable(&"x".repeat(10_000)).len(), LONGEST_LINE);
    }

    #[test]
    fn colours_leave_no_trace() {
        let line = "\x1b[34m\x1b[1mtrain: \x1b[0m480 images [0 empty]\x1b[38;5;1m!\x1b[K";
        assert_eq!(printable(line), "train: 480 images [0 empty]!");
        assert_eq!(
            printable("cut in the middle of a colour \x1b[3"),
            "cut in the middle of a colour "
        );
    }

    #[test]
    fn a_program_may_choose_its_colours_but_nothing_else() {
        let line = "\x1b[1;32mloss\x1b[0m \x1b[38;2;255;0;0m0.5";
        assert_eq!(coloured(line), line);
        assert_eq!(coloured("\x1b[31mlo\x1b[2Jss\x07 0.5\u{202e}\x1b[5;5H"), "\x1b[31mloss 0.5");
        assert_eq!(coloured("\x1b[31mcut in the middle of a colour \x1b[3"), {
            "\x1b[31mcut in the middle of a colour "
        });
        // There is nothing to see.
        assert_eq!(coloured("\x1b[31m\x1b[0m"), "");
    }

    #[test]
    fn a_line_is_not_too_long_whatever_its_colours_are() {
        let rainbow = coloured(&"\x1b[31mx".repeat(10_000));
        // Without more colours, but no letter is missing.
        let rest = "x".repeat(LONGEST_LINE - MOST_COLOURS);
        assert_eq!(rainbow, "\x1b[31mx".repeat(MOST_COLOURS) + &rest);
        let long = coloured(&format!("\x1b[31m{}\x1b[0m!", "x".repeat(10_000)));
        assert_eq!(long, format!("\x1b[31m{}\x1b[0m", "x".repeat(LONGEST_LINE)));
        let absurd = format!("\x1b[{}mloss", "1;".repeat(LONGEST_CODE));
        assert_eq!(coloured(&absurd), "loss");
    }

    #[test]
    fn the_columns_of_a_table_stay_apart() {
        assert_eq!(printable("epoch\tloss\n"), "epoch   loss");
        assert_eq!(printable("10\t0.5"), "10      0.5");
        assert_eq!(coloured("\x1b[1mepoch\x1b[0m\tloss"), "\x1b[1mepoch\x1b[0m   loss");
        assert_eq!(printable(&"\t".repeat(1000)), "", "only spaces");
        assert_eq!(printable(&format!("{}!", "\t".repeat(1000))).len(), LONGEST_LINE);
    }

    #[test]
    fn a_name_cannot_turn_the_rest_of_the_line_around() {
        assert_eq!(printable("laptop\u{202e}"), "laptop");
        assert_eq!(for_the_terminal("\u{2067}pc\u{2069}  not trusted"), "pc  not trusted");
        assert_eq!(printable("portatile di Zoë, ノート, محمول"), "portatile di Zoë, ノート, محمول");
    }

    #[test]
    fn a_reason_keeps_its_lines_but_not_too_many() {
        let reason = "it failed, after printing:\n\x1b[31mhello\x1b[0m\nbye";
        assert_eq!(printable_lines(reason), "it failed, after printing:\nhello\nbye");
        assert_eq!(printable_lines(&"line\n".repeat(10_000)).lines().count(), MOST_LINES);
        assert_eq!(for_the_terminal("one\ntwo\x1b[2J"), "one\ntwo[2J");
    }
}
