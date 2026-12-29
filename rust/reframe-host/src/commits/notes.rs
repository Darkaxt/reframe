//! The notes that wait for their thread's next hook. They are in `<profile>/commit-notes.json` too: one that was ready only
//! after the thread's last hook is still there when the host is another one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::record::KEPT_DAYS;
use crate::thread_facts::{exclusive, replace};

const FILE: &str = "commit-notes.json";

#[derive(Clone, Deserialize, Serialize)]
struct Note {
    thread: String,
    /// Unix seconds.
    at: i64,
    text: String,
}

pub(super) struct Notes {
    profile: PathBuf,
    waiting: Mutex<HashMap<String, Vec<String>>>,
}

impl Notes {
    pub fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            waiting: Mutex::default(),
        }
    }

    pub fn add(&self, thread: String, text: String, now: i64) {
        // Not saved, it still waits in this host.
        let _ = change(&self.profile, |notes| {
            notes.retain(|note| note.at > now - KEPT_DAYS * 86_400);
            notes.push(Note {
                thread: thread.clone(),
                at: now,
                text: text.clone(),
            });
        });
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.entry(thread).or_default().push(text);
        }
    }

    /// A client of the thread starts in this host: what waits is what the file has.
    pub fn starts(&self, thread: &str) {
        let Some(notes) = read(&self.profile) else {
            return;
        };
        let notes: Vec<String> = notes
            .into_iter()
            .filter(|note| note.thread == thread)
            .map(|note| note.text)
            .collect();
        if let Ok(mut waiting) = self.waiting.lock() {
            waiting.remove(thread);
            if !notes.is_empty() {
                waiting.insert(thread.to_owned(), notes);
            }
        }
    }

    pub fn wait(&self, thread: &str) -> bool {
        self.waiting.lock().is_ok_and(|waiting| waiting.contains_key(thread))
    }

    pub fn take(&self, thread: &str) -> Option<Vec<String>> {
        self.waiting.lock().ok()?.remove(thread)
    }

    pub fn put_back(&self, thread: &str, mut notes: Vec<String>) {
        if let Ok(mut waiting) = self.waiting.lock() {
            let later = waiting.entry(thread.to_owned()).or_default();
            notes.append(later);
            *later = notes;
        }
    }

    /// The thread has these now.
    pub fn given(&self, thread: &str, texts: &[String]) {
        let _ = change(&self.profile, |notes| {
            notes.retain(|note| note.thread != thread || !texts.contains(&note.text));
        });
    }
}

/// None when the file cannot be read now; one that is not there or is broken has none.
fn read(profile: &Path) -> Option<Vec<Note>> {
    match std::fs::read(profile.join(FILE)) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).unwrap_or_default()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

fn change(profile: &Path, with: impl FnOnce(&mut Vec<Note>)) -> std::io::Result<()> {
    let _alone = exclusive(profile)?;
    let mut notes = read(profile).ok_or(std::io::ErrorKind::WouldBlock)?;
    with(&mut notes);
    replace(&profile.join(FILE), &serde_json::to_vec(&notes)?)
}
