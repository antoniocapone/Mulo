//! Spoils messages and files at random, in ways that nobody has thought of.
//!
//! The same number always gives the same damage, so what has gone wrong once can
//! be tried again. `FIRST_CASE=5000 cargo test damaged` begins from another number,
//! and so tries other damages than usual.

use std::env;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde_json::{Value, json};

pub struct Damage(StdRng);

impl Damage {
    pub fn new(case: u64) -> Damage {
        let first: u64 = env::var("FIRST_CASE").map_or(0, |first| first.parse().unwrap());
        Damage(StdRng::seed_from_u64(first + case))
    }

    /// Chooses one of so many things.
    pub fn one_of(&mut self, count: usize) -> usize {
        self.0.random_range(0..count.max(1))
    }

    pub fn happens(&mut self, probability: f64) -> bool {
        self.0.random_bool(probability)
    }

    /// Changes something inside this value, or all of it.
    pub fn spoil_json(&mut self, value: &mut Value) {
        let goes_deeper = self.happens(0.95);
        match value {
            Value::Array(list) if !list.is_empty() && goes_deeper => {
                let place = self.one_of(list.len());
                match self.one_of(8) {
                    0 => drop(list.remove(place)),
                    1 => list.push(list[place].clone()),
                    _ => self.spoil_json(&mut list[place]),
                }
            }
            Value::Object(fields) if !fields.is_empty() && goes_deeper => {
                let name = fields.keys().nth(self.one_of(fields.len())).unwrap().clone();
                match self.one_of(16) {
                    0 => drop(fields.remove(&name)),
                    _ => self.spoil_json(&mut fields[&name]),
                }
            }
            Value::Number(_) if goes_deeper => *value = self.absurd_number(),
            Value::String(text) if goes_deeper => *text = self.absurd_text(text),
            _ => *value = self.nonsense(),
        }
    }

    fn nonsense(&mut self) -> Value {
        match self.one_of(6) {
            0 => Value::Null,
            1 => json!(true),
            2 => json!([]),
            3 => json!({}),
            4 => self.absurd_number(),
            _ => json!(self.absurd_text("")),
        }
    }

    pub fn absurd_number(&mut self) -> Value {
        let numbers = [
            json!(0),
            json!(1),
            json!(-1),
            json!(0.5),
            json!(1e-300),
            json!(1e300),
            json!(-1e300),
            json!(u32::MAX),
            json!(i64::MIN),
            json!(i64::MAX),
            json!(u64::MAX),
        ];
        numbers[self.one_of(numbers.len())].clone()
    }

    /// A text that nobody would write, which may contain the right one.
    pub fn absurd_text(&mut self, right: &str) -> String {
        match self.one_of(12) {
            0 => String::new(),
            1 => "../../../etc/passwd".into(),
            2 => "/etc/passwd".into(),
            3 => format!("\x1b[2J\r\n\u{202e}\u{feff}{right}"),
            4 => format!("{}{right}", "x".repeat(300)),
            5 => format!("{}{right}", "x/".repeat(3000)),
            6 => format!("{right}\0"),
            7 => format!("\0{right}"),
            8 => self.absurd_number().to_string(),
            // Sizes and times are texts too, such as "2GB".
            9 => format!("{}{right}", self.absurd_number()),
            _ => {
                let mut bytes = right.as_bytes().to_vec();
                self.spoil_bytes(&mut bytes);
                String::from_utf8_lossy(&bytes).into_owned()
            }
        }
    }

    /// Does what a broken disk or a careless program may do to a file.
    pub fn spoil_bytes(&mut self, content: &mut Vec<u8>) {
        for _ in 0..1 + self.one_of(3) {
            let start = self.one_of(content.len());
            let end = content.len().min(start + 1 + self.one_of(16));
            match self.one_of(6) {
                0 => content.truncate(start),
                1 => drop(content.drain(start..end)),
                2 => drop(content.splice(start..start, content[start..end].to_vec())),
                3 => content[start..end].fill(0),
                4 => content[start..end].fill(0xff),
                _ => {
                    let bit = 1 << self.one_of(8);
                    content[start..end].iter_mut().take(1).for_each(|byte| *byte ^= bit);
                }
            }
        }
    }
}
