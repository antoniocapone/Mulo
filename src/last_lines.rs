//! The last lines of whatever may never stop talking, such as a job.

use std::collections::VecDeque;

/// This is enough for a reader to catch up.
pub const MOST_LINES: usize = 1000;

#[derive(Debug, Clone, Default)]
pub struct LastLines {
    lines: VecDeque<String>,
    /// How many came before these.
    forgotten: usize,
}

impl LastLines {
    pub fn add(&mut self, line: String) {
        if self.lines.len() == MOST_LINES {
            self.lines.pop_front();
            self.forgotten += 1;
        }
        self.lines.push_back(line);
    }

    /// Counts some lines that never got here. The ones of before are forgotten too, so that
    /// nothing is missing among those that are left.
    pub fn skip(&mut self, lost: usize) {
        self.forgotten = self.count() + lost;
        self.lines.clear();
    }

    /// How many lines there have been so far, with those that are forgotten.
    pub fn count(&self) -> usize {
        self.forgotten + self.lines.len()
    }

    /// The lines for a reader who has seen the first ones, up to this number. Also returns
    /// how many of those that they have not seen are forgotten.
    pub fn after(&self, seen: usize) -> (usize, impl Iterator<Item = &String>) {
        let lost = self.forgotten.saturating_sub(seen);
        (lost, self.lines.iter().skip(seen.saturating_sub(self.forgotten)))
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.lines.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}
