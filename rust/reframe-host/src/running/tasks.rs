//! What runs in one thread, from what its client's lines and lists say.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

/// A command is told up to this many bytes.
const LONGEST_COMMAND: usize = 32 * 1024;
/// A task whose end was read this shortly before the client's list came may still be in it.
const LIST_LAG_MS: i64 = 2_000;
/// A monitor that ran out is gone this long after, when its client said nothing.
const GRACE_MS: i64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Shell,
    Monitor,
    Agent,
    Other,
}

impl Kind {
    /// The client's word for it, in its lists and in its lines.
    pub fn of(word: &str) -> Self {
        match word {
            "shell" | "local_bash" => Self::Shell,
            "monitor" => Self::Monitor,
            "subagent" | "local_agent" | "teammate" => Self::Agent,
            _ => Self::Other,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Monitor => "monitor",
            Self::Agent => "agent",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Work {
    pub id: String,
    pub kind: Kind,
    pub description: Option<String>,
    pub command: Option<String>,
    pub since_ms: i64,
    pub until_ms: Option<i64>,
    pub output: Option<PathBuf>,
    /// When the client said that it runs on its own.
    pub told_ms: i64,
}

#[derive(Default)]
pub(super) struct Tasks {
    work: Vec<Work>,
    /// Those that ended, and when: a line read again does not bring them back.
    over: HashMap<String, i64>,
    /// What was started before belongs to a process that is gone.
    pub since_ms: i64,
    listed_ms: i64,
    /// The folder of the outputs, once one was named.
    folder: Option<PathBuf>,
    /// One that names no output came since the folder was looked for.
    unplaced: bool,
}

impl Tasks {
    /// A new process of the client, or none: nothing of the one before runs.
    pub fn clear(&mut self, now_ms: i64) {
        *self = Self {
            since_ms: now_ms,
            folder: self.folder.take(),
            ..Self::default()
        };
    }

    pub fn any(&self) -> bool {
        !self.work.is_empty()
    }

    pub fn started(&mut self, mut new: Work) {
        if let Some(folder) = new.output.as_deref().and_then(Path::parent) {
            self.folder = Some(folder.to_path_buf());
        }
        // agy writes whole seconds.
        if new.told_ms + 1_000 <= self.since_ms || self.over.contains_key(&new.id) {
            return;
        }
        if let Some(command) = &mut new.command {
            shorten(command);
        }
        if let Some(known) = self.work.iter_mut().find(|work| work.id == new.id) {
            // The list shortens the texts and does not say since when it runs.
            known.since_ms = known.since_ms.min(new.since_ms);
            known.description = new.description.or(known.description.take());
            known.command = new.command.or(known.command.take());
            known.until_ms = new.until_ms.or(known.until_ms);
            known.output = new.output.or(known.output.take());
            return;
        }
        // Read only after a list that no longer had it.
        if new.told_ms > self.listed_ms {
            self.unplaced |= new.output.is_none();
            self.work.push(new);
        }
    }

    pub fn ended(&mut self, id: &str, at_ms: i64) {
        // The notice of an agent's earlier end, read again after it was sent another message.
        let again = |work: &Work| work.kind == Kind::Agent && work.id == id && work.told_ms > at_ms;
        if self.work.iter().any(again) {
            return;
        }
        self.work.retain(|work| work.id != id);
        self.over.insert(id.to_owned(), at_ms);
    }

    pub fn all_ended(&mut self, at_ms: i64) {
        for work in std::mem::take(&mut self.work) {
            self.over.insert(work.id, at_ms);
        }
    }

    /// The client's whole list at the end of a turn: it decides.
    pub fn listed(&mut self, list: &[Value], at_ms: i64) {
        let on = |entry: &&Value| {
            let status = entry["status"].as_str().unwrap_or("running");
            entry["id"].is_string() && !is_over(status)
        };
        let list: Vec<&Value> = list.iter().filter(on).collect();
        let gone: Vec<String> = self
            .work
            .iter()
            .filter(|work| work.told_ms <= at_ms && !list.iter().any(|entry| entry["id"] == work.id.as_str()))
            .map(|work| work.id.clone())
            .collect();
        for id in gone {
            self.ended(&id, at_ms);
        }
        for entry in list {
            let id = entry["id"].as_str().unwrap_or_default();
            if self.work.iter().any(|work| work.id == id) {
                continue;
            }
            if self.over.get(id).is_some_and(|end| *end > at_ms - LIST_LAG_MS) {
                continue;
            }
            // An agent that was sent another message runs again.
            self.over.remove(id);
            let text = |key: &str| entry[key].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
            let output = self.output(id);
            self.unplaced |= output.is_none();
            self.work.push(Work {
                id: id.to_owned(),
                kind: Kind::of(entry["type"].as_str().unwrap_or_default()),
                description: text("description").or_else(|| text("server")),
                command: text("command"),
                since_ms: output.as_deref().and_then(made_ms).unwrap_or(at_ms).min(at_ms),
                until_ms: None,
                output,
                told_ms: at_ms,
            });
        }
        self.listed_ms = at_ms;
    }

    pub fn expire(&mut self, now_ms: i64) {
        let out = |work: &Work| work.until_ms.is_some_and(|until| until + GRACE_MS <= now_ms);
        let ids: Vec<String> = self.work.iter().filter(|w| out(w)).map(|w| w.id.clone()).collect();
        for id in ids {
            self.ended(&id, now_ms);
        }
    }

    /// Another conversation writes elsewhere.
    pub fn forget_folder(&mut self) {
        self.folder = None;
    }

    /// Looks up where the client writes the outputs of the session with this transcript, for one that names no file itself.
    pub fn find_folder(&mut self, transcript: &Path, base: &Path) {
        if self.folder.is_some() || !std::mem::take(&mut self.unplaced) {
            return;
        }
        let Some(session) = transcript.file_stem() else {
            return;
        };
        let folders = std::fs::read_dir(base.join("claude")).into_iter().flatten().flatten();
        self.folder = folders
            .map(|folder| folder.path().join(session).join("tasks"))
            .find(|tasks| tasks.is_dir());
    }

    fn output(&self, id: &str) -> Option<PathBuf> {
        Some(self.folder.as_ref()?.join(format!("{id}.output")))
    }

    /// The oldest first.
    pub fn to_json(&self) -> Value {
        let mut work: Vec<&Work> = self.work.iter().collect();
        work.sort_by_key(|work| work.since_ms);
        let one = |work: &Work| {
            // An agent's file holds its conversation as JSON or nothing: not an output to read.
            let output = match work.kind {
                Kind::Agent => None,
                _ => work.output.clone().or_else(|| self.output(&work.id)),
            };
            json!({
                "id": work.id,
                "kind": work.kind.word(),
                "description": work.description,
                "command": work.command,
                "since": work.since_ms,
                "until": work.until_ms,
                "output": output,
            })
        };
        work.into_iter().map(one).collect()
    }
}

pub(super) fn is_over(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "killed" | "stopped" | "canceled" | "cancelled"
    )
}

/// When the file was made: a task's output is made as it starts.
pub(super) fn made_ms(file: &Path) -> Option<i64> {
    let made = std::fs::metadata(file).ok()?.created().ok()?;
    i64::try_from(made.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

fn shorten(text: &mut String) {
    if text.len() > LONGEST_COMMAND {
        let mut end = LONGEST_COMMAND;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
}
