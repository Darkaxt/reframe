//! The record of deliveries: `<profile>/deliveries.jsonl`, append only, one line per request that changed something:
//! `{ owner, at, request, events }`. Only the shell writes it (Deliveries.cs), once it has made the thread or accepted the
//! message; for a request it refused, `events` is empty. An owner's state is its events in order, the last word wins; a
//! line that cannot be read is passed over.

use std::collections::{HashMap, HashSet};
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
    /// The requests that the shell has carried out or refused.
    pub settled: HashSet<String>,
}

impl Book {
    /// The record to decide by. A missing one is empty; one that the shell could not add to is an error too, as nothing
    /// may be refused by it.
    pub fn open(profile: &Path, owner: &str) -> std::io::Result<Self> {
        let file = profile.join(FILE);
        let bytes = match std::fs::read(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            other => other?,
        };
        std::fs::OpenOptions::new().create(true).append(true).open(&file)?;
        let mut book = Self::default();
        for line in String::from_utf8_lossy(&bytes).lines() {
            match serde_json::from_str::<Value>(line) {
                Ok(request) if request["owner"] == owner => {
                    book.settled.extend(request["request"].as_str().map(str::to_owned));
                    for event in request["events"].as_array().into_iter().flatten() {
                        book.apply(event, request["at"].as_i64().unwrap_or(0));
                    }
                }
                _ => {}
            }
        }
        Ok(book)
    }

    fn apply(&mut self, event: &Value, at: i64) {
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
                        since: at,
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
