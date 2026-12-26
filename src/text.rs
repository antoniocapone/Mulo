//! Makes what others write safe to show.
//!
//! Names, reasons and what programs print come from other machines. Without care,
//! special characters could take control of the terminal, or turn a line around
//! so that it seems to say something else.

const LONGEST_LINE: usize = 500;
/// More than a unit has to say about why it failed.
const MOST_LINES: usize = 30;

/// Prepares a line written by someone else's program to be shown.
pub fn printable(line: &str) -> String {
    // Progress bars rewrite the same line: only their last state matters.
    let last_state = line.trim_end().rsplit('\r').next().unwrap_or_default();
    let text = without_colours(last_state);
    text.chars().filter(|letter| is_harmless(*letter)).take(LONGEST_LINE).collect()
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

/// Many programs write in colour. The code of a colour goes from "\x1b[" to the
/// next letter.
fn without_colours(line: &str) -> String {
    let mut parts = line.split("\x1b[");
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let end_of_code = part.find(|letter: char| letter.is_ascii_alphabetic());
        text.push_str(end_of_code.map_or("", |end| &part[end + 1..]));
    }
    text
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
