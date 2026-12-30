//! The record of deliveries: `<profile>/deliveries.jsonl`, one line per event, append only. An owner's state is its
//! events in order, the last word wins; a line that cannot be read is passed over.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde_json::Value;

const FILE: &str = "deliveries.jsonl";

/// What a delivery is compared by.
pub(super) fn key(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Open {
    pub name: String,
    pub since: i64,
    /// The deliveries (their keys) that wait until this repair has ended.
    pub over: Vec<String>,
}

/// One owner's deliveries.
#[derive(Debug, Default)]
pub(super) struct Book {
    pub open: Vec<Open>,
    /// Those that have ended, with how.
    pub ended: HashMap<String, String>,
    /// The delivery a worker (its thread's id) was given to with a message.
    pub moved: HashMap<String, String>,
    /// The workers asked for, by delivery.
    pub workers: HashMap<String, HashSet<String>>,
}

impl Book {
    /// The record to decide by: one that cannot be added to is an error too, as nothing may be refused by it.
    pub fn open(profile: &Path, owner: &str) -> std::io::Result<Self> {
        let book = Self::read(profile, owner)?;
        writable(profile)?;
        Ok(book)
    }

    /// A missing record is an empty one.
    fn read(profile: &Path, owner: &str) -> std::io::Result<Self> {
        let bytes = match std::fs::read(profile.join(FILE)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            other => other?,
        };
        let mut book = Self::default();
        for line in String::from_utf8_lossy(&bytes).lines() {
            match serde_json::from_str::<Value>(line) {
                Ok(event) if event["owner"] == owner => book.apply(&event),
                _ => {}
            }
        }
        Ok(book)
    }

    pub fn apply(&mut self, event: &Value) {
        let text = |field: &str| event[field].as_str().unwrap_or("").to_owned();
        let name = text("delivery");
        let id = key(&name);
        if id.is_empty() {
            return;
        }
        match event["event"].as_str() {
            Some("opened") => {
                self.ended.remove(&id);
                if self.find(&id).is_none() {
                    self.open.push(Open {
                        name,
                        since: event["at"].as_i64().unwrap_or(0),
                        over: Vec::new(),
                    });
                }
            }
            Some("ended") => {
                self.open.retain(|open| key(&open.name) != id);
                self.release(&id);
                self.ended.insert(id, text("word"));
            }
            Some("exception") => {
                self.release(&id);
                let over = event["over"].as_array().into_iter().flatten();
                let over: Vec<String> = over.filter_map(Value::as_str).map(key).collect();
                if let Some(open) = self.open.iter_mut().find(|open| key(&open.name) == id) {
                    open.over = over;
                }
            }
            Some("worker") => {
                if let Some(thread) = event["id"].as_str() {
                    self.moved.insert(thread.to_owned(), name);
                }
                self.workers.entry(id).or_default().insert(text("worker"));
            }
            _ => {}
        }
    }

    /// It waits for no repair any more.
    fn release(&mut self, id: &str) {
        for open in &mut self.open {
            open.over.retain(|waits| waits != id);
        }
    }

    pub fn find(&self, id: &str) -> Option<&Open> {
        self.open.iter().find(|open| key(&open.name) == id)
    }

    /// The repairs that go before it.
    pub fn repairs_before(&self, id: &str) -> Vec<&Open> {
        self.open
            .iter()
            .filter(|open| open.over.iter().any(|waits| waits == id))
            .collect()
    }
}

fn writable(profile: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(profile.join(FILE))
}

/// Adds the events in one write (an appending write is not split by another host's), on a line of their own also after
/// a line that was cut off.
pub(super) fn append(profile: &Path, events: &[Value]) -> std::io::Result<()> {
    if events.is_empty() {
        return Ok(());
    }
    let mut file = writable(profile)?;
    let mut text = String::new();
    if file.seek(SeekFrom::End(0))? > 0 {
        let mut last = [0u8];
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            text.push('\n');
        }
    }
    for event in events {
        text.push_str(&format!("{event}\n"));
    }
    file.write_all(text.as_bytes())
}
