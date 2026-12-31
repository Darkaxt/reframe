//! Non-destructive branch at a chat message. See Reframe TranscriptFork and
//! https://github.com/Twigpine/openclaude @ 2fb88b8 session persistence.
use crate::history::History;
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

fn id(path: &Path) -> Result<Uuid, String> {
    let stem = path.file_stem().and_then(|v| v.to_str()).unwrap_or_default();
    Uuid::parse_str(stem)
        .ok()
        .filter(|v| format!("{v}.jsonl") == path.file_name().unwrap_or_default().to_string_lossy())
        .ok_or_else(|| "Expected UUID.jsonl".into())
}
fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn has_block_type(row: &Value, block_type: &str) -> bool {
    row["message"]["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == block_type))
}

fn read_source_row(reader: &mut impl BufRead, line: &mut Vec<u8>, from: &str) -> Result<Option<Value>, String> {
    line.clear();
    let n = reader
        .take(crate::history::MAX_RECORD + 1)
        .read_until(b'\n', line)
        .map_err(io)?;
    if n == 0 {
        return Ok(None);
    }
    if n as u64 > crate::history::MAX_RECORD || line.last() != Some(&b'\n') {
        return Err("Invalid source record".into());
    }
    let row: Value = serde_json::from_slice(line).map_err(io)?;
    if row["sessionId"] != from {
        return Err("Source session mismatch".into());
    }
    Ok(Some(row))
}

pub(crate) fn latest_branch_point(source: &Path, from: &str, cancel: &AtomicBool) -> Result<String, String> {
    let mut reader = BufReader::new(File::open(source).map_err(io)?);
    let mut line = Vec::new();
    let mut last = None;
    while let Some(row) = read_source_row(&mut reader, &mut line, from)? {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        if row["subtype"] == "compact_boundary" {
            // Clear and compaction both replace the active context. A default
            // branch must not silently recover a cut from before that reset.
            last = None;
        } else if row["type"] == "assistant" && !has_block_type(&row, "tool_use") {
            let id = row["uuid"].as_str().ok_or("Missing record id")?;
            Uuid::parse_str(id).map_err(|_| "Invalid message UUID")?;
            last = Some(id.to_owned());
        }
    }
    last.ok_or_else(|| "No completed assistant message to branch from".into())
}

/// Shared prefix streamer used by both idle `fork_session` and in-place
/// `/branch`. Rejects splitting inside a `tool_use`/`tool_result` batch, clears
/// pending goals, and optionally strips `agent_worktree` rows while preserving
/// `parentUuid` lineage.
// Keep source/destination identities and cut behavior explicit at both callers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_prefix(
    source: &Path,
    candidate: &Path,
    from: &str,
    to: &str,
    at: &str,
    before: bool,
    strip_worktree: bool,
    title: Option<&str>,
) -> Result<(), String> {
    let mut reader = BufReader::new(File::open(source).map_err(io)?);
    let mut out = File::create_new(candidate).map_err(io)?;
    let mut line = Vec::new();
    let mut last_uuid: Option<String> = None;
    loop {
        let mut row = read_source_row(&mut reader, &mut line, from)?.ok_or("Branch point not found")?;
        let selected = row["uuid"] == at;
        if selected {
            if row["type"] != if before { "user" } else { "assistant" } {
                return Err("Expected a chat message boundary".into());
            }
            if before && has_block_type(&row, "tool_result") {
                return Err("Cannot branch before a tool_result message".into());
            }
            if !before && has_block_type(&row, "tool_use") {
                return Err("Cannot branch after an unfinished tool_use message".into());
            }
            if before {
                break;
            }
        }
        if strip_worktree && row["subtype"] == "agent_worktree" {
            continue;
        }
        row["sessionId"] = json!(to);
        if let Some(fields) = row.as_object_mut() {
            fields.remove("customTitle");
            fields.remove("sessionBranch");
        }
        if let Some(title) = title.filter(|_| last_uuid.is_none()) {
            row["customTitle"] = json!(title);
            row["sessionBranch"] = json!({
                "branchedFromSessionId": from,
                "branchedAtMessageId": at,
                "before": before,
            });
        }
        if strip_worktree {
            row["parentUuid"] = match &last_uuid {
                Some(p) => json!(p),
                None => Value::Null,
            };
        }
        if row["subtype"] == "agent_goal" {
            row["goal"] = Value::Null;
        }
        last_uuid = row["uuid"].as_str().map(str::to_owned);
        serde_json::to_writer(&mut out, &row).map_err(io)?;
        out.write_all(b"\n").map_err(io)?;
        if selected {
            break;
        }
    }
    out.sync_all().map_err(io)?;
    Ok(())
}

/// Stream only the selected prefix. Never carry pending goals to another
/// thread, rewrite text inside messages, or publish a partial tool batch.
pub fn fork_session(
    source: &Path,
    destination: &Path,
    root: &Path,
    provider: &str,
    at: &str,
    before: bool,
) -> Result<(), String> {
    let from = id(source)?.to_string();
    let to = id(destination)?.to_string();
    if from == to || Uuid::parse_str(at).is_err() {
        return Err("Invalid branch point or destination".into());
    }
    let folder = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(source.with_extension("lock"))
        .map_err(io)?;
    lock.try_lock_exclusive()
        .map_err(|_| "Source is in use; wait until idle")?;
    let staging = tempfile::tempdir_in(folder).map_err(io)?;
    let candidate = staging.path().join(format!("{to}.jsonl"));
    copy_prefix(source, &candidate, &from, &to, at, before, false, None)?;
    let checked = History::open(&candidate, root, provider, true)?;
    if checked.messages.is_empty() {
        return Err("No messages before this point".into());
    }
    drop(checked);
    // Same volume, atomic no-clobber publication. The private staging link is removed on drop.
    std::fs::hard_link(candidate, destination).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_branch_never_selects_an_assistant_before_clear_or_compaction() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for boundary in [Value::Null, json!({"role":"user","content":"summary"})] {
            let source = root.join(format!("{}.jsonl", Uuid::new_v4()));
            let mut history = History::open(&source, root, "chatgpt", false).unwrap();
            let from = history.id.to_string();
            let cancel = AtomicBool::new(false);
            let latest = || latest_branch_point(&source, &from, &cancel);
            history
                .append("chatgpt", json!({"role":"user","content":"old question"}), "")
                .unwrap();
            history
                .append("chatgpt", json!({"role":"assistant","content":"old reply"}), "")
                .unwrap();
            let old = latest().unwrap();
            history.append("chatgpt", boundary, "compact_boundary").unwrap();
            assert!(latest().is_err());
            history
                .append("chatgpt", json!({"role":"user","content":"new question"}), "")
                .unwrap();
            assert!(latest().is_err());
            history
                .append("chatgpt", json!({"role":"assistant","content":"new reply"}), "")
                .unwrap();
            let rows = std::fs::read_to_string(&source).unwrap();
            let reply: Value = serde_json::from_str(rows.lines().last().unwrap()).unwrap();
            assert_eq!(latest().unwrap(), reply["uuid"].as_str().unwrap());
            drop(history);

            let explicit = root.join(format!("{}.jsonl", Uuid::new_v4()));
            fork_session(&source, &explicit, root, "chatgpt", &old, false).unwrap();
            let copy = History::open(&explicit, root, "chatgpt", true).unwrap();
            assert_eq!(copy.messages.len(), 2);
            assert_eq!(copy.messages[1]["content"], "old reply");
        }
    }

    #[test]
    fn fork_preserves_text_and_source_but_not_goals_or_unfinished_calls() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let new_path = || root.join(format!("{}.jsonl", Uuid::new_v4()));
        let source = new_path();
        let dest = new_path();
        let mut h = History::open(&source, root, "chatgpt", false).unwrap();
        h.goal = Some("only here".into());
        h.append("chatgpt", Value::Null, "agent_goal").unwrap();
        h.append("chatgpt", json!({"role":"user","content":h.id.to_string()}), "")
            .unwrap();
        h.append("chatgpt", json!({"role":"assistant","content":"answer"}), "")
            .unwrap();
        h.append("chatgpt", json!({"role":"user","content":"later"}), "")
            .unwrap();
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[{"type":"tool_use","id":"pending"}]}),
            "",
        )
        .unwrap();
        let original = std::fs::read_to_string(&source).unwrap();
        let ids: Vec<_> = original
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["uuid"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        let fork = |at: usize, before: bool| fork_session(&source, &dest, root, "chatgpt", &ids[at], before);
        assert!(fork(3, false).is_err());
        drop(h);
        assert!(fork(5, false).is_err());
        assert!(!dest.exists());
        fork(4, true).unwrap();
        assert!(fork(3, false).is_err());
        let copy = History::open(&dest, root, "chatgpt", true).unwrap();
        assert_eq!(copy.messages.len(), 2);
        assert!(copy.goal.is_none());
        assert_eq!(copy.messages[0]["content"], id(&source).unwrap().to_string());
        assert_eq!(std::fs::read_to_string(source).unwrap(), original);
    }
}
