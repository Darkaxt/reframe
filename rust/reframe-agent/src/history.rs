//! Append-only JSONL inspired by OpenClaude session persistence (https://github.com/Twigpine/openclaude @ 2fb88b8).
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};
use uuid::Uuid;

const MAX_RECORD: u64 = 4 * 1024 * 1024;
const MAX_ACTIVE: usize = 8 * 1024 * 1024;

pub struct History {
    file: File,
    _lock: File,
    pub id: Uuid,
    pub goal: Option<String>,
    parent: Option<String>,
    cwd: String,
    pub messages: Vec<Value>,
    pub bytes: usize,
    broken: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl History {
    pub fn open(path: &Path, cwd: &Path, provider: &str, resume: bool) -> Result<Self, String> {
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            return Err("Expected a UUID.jsonl session file".into());
        }
        let id = Uuid::parse_str(path.file_stem().and_then(|s| s.to_str()).unwrap_or_default())
            .map_err(|_| "Expected a UUID.jsonl session file")?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("lock"))
            .map_err(err)?;
        lock.try_lock_exclusive().map_err(|_| "Session is in use")?;
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(!resume)
            .open(path)
            .map_err(err)?;
        let mut history = Self {
            file,
            _lock: lock,
            id,
            parent: None,
            goal: None,
            cwd: cwd.display().to_string(),
            messages: vec![],
            bytes: 0,
            broken: false,
        };
        if resume {
            let mut reader = BufReader::new(history.file.try_clone().map_err(err)?);
            let mut line = Vec::new();
            loop {
                line.clear();
                if reader
                    .by_ref()
                    .take(MAX_RECORD + 1)
                    .read_until(b'\n', &mut line)
                    .map_err(err)?
                    == 0
                {
                    break;
                }
                if line.len() as u64 > MAX_RECORD || line.last() != Some(&b'\n') {
                    return Err("Partial or oversized session record; preserved without modification".into());
                }
                let mut row: Value = serde_json::from_slice(&line).map_err(err)?;
                if row["sessionId"] != id.to_string()
                    || row["agentProvider"] != provider
                    || row["cwd"] != history.cwd
                    || row["parentUuid"].as_str() != history.parent.as_deref()
                {
                    return Err(
                        "Session provider, directory or lineage mismatch; resume only a matching Reframe Agent session"
                            .into(),
                    );
                }
                history.parent = Some(row["uuid"].as_str().ok_or("Missing record id")?.to_owned());
                if row["subtype"] == "agent_goal" {
                    history.goal = row["goal"].as_str().map(str::to_owned);
                }
                if row["subtype"] == "compact_boundary" {
                    history.messages.clear();
                    history.bytes = 0;
                }
                if row["message"].is_object() {
                    history.push(row["message"].take(), line.len())?;
                }
            }
            if history.parent.is_none() {
                return Err("Empty transcript".into());
            }
            history.recover_tools()?;
        } else {
            history.append(provider, Value::Null, "init")?;
        }
        Ok(history)
    }

    fn recover_tools(&mut self) -> Result<(), String> {
        if let Some(last) = self.messages.last() {
            if last["role"] == "assistant"
                && last["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_use"))
            {
                return Err("Interrupted tool batch; inspect effects before continuing. Nothing was replayed.".into());
            }
        }
        Ok(())
    }

    fn push(&mut self, mut message: Value, size: usize) -> Result<(), String> {
        self.bytes += size;
        if self.bytes > MAX_ACTIVE || self.messages.len() >= 4096 {
            return Err("Active context limit exceeded".into());
        }
        self.messages
            .push(json!({"role":message["role"].take(),"content":message["content"].take()}));
        Ok(())
    }

    pub fn append(&mut self, provider: &str, message: Value, subtype: &str) -> Result<(), String> {
        if self.broken {
            return Err("Session requires reopening after a write failure".into());
        }
        let id = Uuid::new_v4().to_string();
        let compact = subtype == "compact_boundary";
        let mut row = json!({"uuid":id,"parentUuid":self.parent,"sessionId":self.id.to_string(),"cwd":self.cwd,"timestamp":OffsetDateTime::now_utc().format(&Rfc3339).map_err(err)?,"isSidechain":false,"agentProvider":provider,"type":if subtype.is_empty(){message["role"].as_str().ok_or("Missing role")?}else{"system"}});
        if !subtype.is_empty() {
            row["subtype"] = json!(subtype);
        }
        if subtype == "agent_goal" {
            row["goal"] = json!(self.goal);
        }
        if !message.is_null() {
            row["message"] = message;
        }
        let mut data = serde_json::to_vec(&row).map_err(err)?;
        data.push(b'\n');
        if data.len() as u64 > MAX_RECORD
            || (!compact && (self.bytes + data.len() > MAX_ACTIVE || self.messages.len() >= 4096))
        {
            return Err("Record exceeds active context limit; compact before continuing".into());
        }
        self.broken = true;
        self.file
            .write_all(&data)
            .and_then(|_| self.file.sync_data())
            .map_err(err)?;
        self.parent = Some(id);
        if compact {
            self.messages.clear();
            self.bytes = 0;
        }
        if row["message"].is_object() {
            self.push(row["message"].take(), data.len())?;
        }
        self.broken = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_resume_keeps_one_lineage_and_locks_out_second_writer() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let path = cwd.join(format!("{}.jsonl", Uuid::new_v4()));
        let mut h = History::open(&path, cwd, "chatgpt", false).unwrap();
        assert!(History::open(&path, cwd, "chatgpt", true).is_err());
        h.append("chatgpt", json!({"role":"user","content":"original"}), "")
            .unwrap();
        h.append(
            "chatgpt",
            json!({"role":"user","content":"summary"}),
            "compact_boundary",
        )
        .unwrap();
        drop(h);
        assert!(History::open(&path, cwd, "gemini", true).is_err());
        let h = History::open(&path, cwd, "chatgpt", true).unwrap();
        assert_eq!(h.messages.len(), 1);
        assert_eq!(h.messages[0]["content"], "summary");
        assert!(std::fs::read_to_string(path).unwrap().contains("original"));
    }
}
