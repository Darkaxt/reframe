//! The record of deliveries: `<profile>/deliveries.jsonl`, one line per event, append only. An owner's state is its
//! events in order, the last word wins; a line that cannot be read is passed over. The events of a request that the
//! shell refused after all do not count: it writes the request's id to `deliveries-withdrawn.txt`, a line each.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde_json::Value;

const FILE: &str = "deliveries.jsonl";
/// Only the shell writes it (Deliveries.cs), so that no two programs' writes meet in one file.
const WITHDRAWN: &str = "deliveries-withdrawn.txt";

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
        let text = |file: &str| match std::fs::read(profile.join(file)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            other => other.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        };
        let events = text(FILE)?;
        let events = events
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["owner"] == owner);
        let withdrawn = text(WITHDRAWN)?;
        let withdrawn = withdrawn.lines().map(str::trim).filter(|id| !id.is_empty()).collect();
        let mut book = Self::default();
        for event in standing(events.collect(), &withdrawn) {
            book.apply(&event);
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

/// The events without those of withdrawn requests. A withdrawn change of delivery stands when a later request that was
/// not withdrawn builds on it: one more worker for the delivery it opened, or a word that ended that one.
fn standing(events: Vec<Value>, withdrawn: &HashSet<&str>) -> Vec<Value> {
    let is = |event: &Value, kind: &str| event["event"] == kind;
    let delivery = |event: &Value| key(event["delivery"].as_str().unwrap_or(""));
    // What each request was for.
    let mut wanted: HashMap<String, String> = HashMap::new();
    for event in events.iter().filter(|event| !is(event, "ended")) {
        if let Some(request) = event["request"].as_str() {
            wanted.insert(request.to_owned(), delivery(event));
        }
    }
    let mut built_on: HashSet<String> = HashSet::new();
    let mut kept = Vec::new();
    for event in events.into_iter().rev() {
        // A closed issue ended its delivery whatever came of the request that found it.
        if let Some(request) = event["request"].as_str() {
            let needed = wanted.get(request).is_some_and(|name| built_on.contains(name));
            if withdrawn.contains(request) && (is(&event, "worker") || !needed) {
                continue;
            }
            // One that opened the delivery itself needs no earlier opening of it. (A withdrawn one stays noted, as its
            // other events stand with it.)
            if !withdrawn.contains(request) && is(&event, "opened") {
                built_on.remove(&delivery(&event));
            } else {
                built_on.insert(delivery(&event));
            }
        }
        kept.push(event);
    }
    kept.reverse();
    kept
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
