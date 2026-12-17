//! Explicit branch recovery, adapted from OpenClaude src/utils/sessionStorage.ts
//! buildConversationChain and applyPreservedSegmentRelinks (Twigpine/openclaude @ 2fb88b8).
use crate::history::MAX_RECORD;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};
use uuid::Uuid;

struct Entry {
    offset: u64,
    size: usize,
    parent: Option<Uuid>,
    boundary: bool,
    group: Option<String>,
    result_of: Option<Uuid>,
}
fn uuid(value: &Value) -> Result<Uuid, String> {
    value
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(|| "Invalid native branch UUID".into())
}
fn io(e: std::io::Error) -> String {
    e.to_string()
}

// Only index offsets, never hold the whole input. The caller denies concurrent writes.
pub(super) fn select(file: File, root: &Path, leaf: Uuid) -> Result<Vec<u8>, String> {
    let mut reader = BufReader::new(file);
    let mut index = HashMap::new();
    let mut session = None;
    let mut workspace = false;
    let mut line = Vec::new();
    let mut offset = 0;
    let mut rows = 0;
    loop {
        line.clear();
        let size = reader
            .by_ref()
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)
            .map_err(io)?;
        if size == 0 {
            break;
        }
        rows += 1;
        let start = offset;
        offset += size as u64;
        if rows > 262_144 || offset > 1024 * 1024 * 1024 || size as u64 > MAX_RECORD || line.last() != Some(&b'\n') {
            return Err("Partial or oversized native branch source".into());
        }
        let row: Value = serde_json::from_slice(&line).map_err(|e| e.to_string())?;
        if row.get("agentProvider").is_some() {
            return Err("Expected native history".into());
        }
        if row["isSidechain"] == true {
            continue;
        }
        let boundary = row["type"] == "system" && row["subtype"] == "compact_boundary";
        if !boundary && !matches!(row["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        if let Some(cwd) = row.get("cwd") {
            if !root.is_absolute() || cwd.as_str().map(Path::new) != Some(root) {
                return Err("Native workspace mismatch".into());
            }
            workspace = true;
        }
        let sid = uuid(&row["sessionId"])?;
        if *session.get_or_insert(sid) != sid {
            return Err("Mixed native sessions".into());
        }
        let id = uuid(&row["uuid"])?;
        let link = row.get("parentUuid").ok_or("Missing native parent link")?;
        let parent = (!link.is_null()).then(|| uuid(link)).transpose()?;
        if boundary && parent.is_some() {
            return Err("Unexpected compact boundary parent".into());
        }
        let group = if row["type"] == "assistant" {
            row["message"]["id"].as_str().filter(|s| !s.is_empty())
        } else {
            None
        };
        if group.is_some_and(|s| s.len() > 256) {
            return Err("Oversized assistant id".into());
        }
        let result_of = if row["type"] == "user"
            && row["message"]["content"]
                .as_array()
                .is_some_and(|bs| bs.iter().any(|b| b["type"] == "tool_result"))
        {
            if row["sourceToolAssistantUUID"].is_null() {
                parent
            } else {
                Some(uuid(&row["sourceToolAssistantUUID"])?)
            }
        } else {
            None
        };
        if index
            .insert(
                id,
                Entry {
                    offset: start,
                    size,
                    parent,
                    boundary,
                    group: group.map(str::to_owned),
                    result_of,
                },
            )
            .is_some()
        {
            return Err("Duplicate native record id".into());
        }
    }
    if !workspace {
        return Err("Missing workspace binding".into());
    }
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut next = Some(leaf);
    let mut bytes = 0;
    while let Some(id) = next {
        let entry = index.get(&id).ok_or("Missing native branch ancestor")?;
        bytes += entry.size;
        if !seen.insert(id) || bytes > 8 * 1024 * 1024 || chain.len() >= 4095 {
            return Err("Cyclic or oversized active branch".into());
        }
        chain.push(id);
        next = entry.parent;
    }
    chain.reverse();
    let mut read = |id: Uuid| -> Result<Value, String> {
        let entry = &index[&id];
        reader.seek(SeekFrom::Start(entry.offset)).map_err(io)?;
        line.resize(entry.size, 0);
        reader.read_exact(&mut line).map_err(io)?;
        serde_json::from_slice(&line).map_err(|e| e.to_string())
    };
    if index[&chain[0]].boundary {
        let boundary = read(chain[0])?;
        if let Some(segment) = boundary["compactMetadata"].get("preservedSegment") {
            let anchor = uuid(&segment["anchorUuid"])?;
            let head = uuid(&segment["headUuid"])?;
            let mut cursor = uuid(&segment["tailUuid"])?;
            let at = chain
                .iter()
                .position(|id| *id == anchor)
                .ok_or("Preserved segment anchor not on chosen branch")?;
            if at == 0 {
                return Err("Expected a marked summary before retained messages".into());
            }
            let mut kept = Vec::new();
            loop {
                let entry = index.get(&cursor).ok_or("Missing preserved segment ancestor")?;
                bytes += entry.size;
                if !seen.insert(cursor)
                    || entry.boundary
                    || entry.offset >= index[&chain[0]].offset
                    || bytes > 8 * 1024 * 1024
                    || kept.len() + chain.len() >= 4095
                {
                    return Err("Invalid or oversized preserved segment".into());
                }
                kept.push(cursor);
                if cursor == head {
                    break;
                }
                cursor = entry.parent.ok_or("Disconnected preserved segment")?;
            }
            chain.splice(at + 1..at + 1, kept.into_iter().rev());
        }
    }
    // Never silently omit a parallel action or splice a sibling from another branch.
    let groups: HashSet<_> = chain.iter().filter_map(|id| index[id].group.as_deref()).collect();
    if index.iter().any(|(id, e)| {
        !seen.contains(id)
            && (e.group.as_deref().is_some_and(|g| groups.contains(g))
                || e.result_of.is_some_and(|owner| seen.contains(&owner)))
    }) {
        return Err("Off-branch assistant fragments or parallel tool results require separate recovery".into());
    }
    let mut out = Vec::with_capacity(bytes);
    let mut parent = Value::Null;
    for id in chain {
        let mut row = read(id)?;
        if index[&id].boundary {
            if let Some(meta) = row["compactMetadata"].as_object_mut() {
                meta.remove("preservedSegment");
            }
            row["logicalParentUuid"] = Value::Null;
        }
        if parent.is_null() {
            row["cwd"] = json!(root);
        }
        row["parentUuid"] = parent;
        parent = row["uuid"].clone();
        serde_json::to_writer(&mut out, &row).map_err(|e| e.to_string())?;
        out.push(b'\n');
    }
    Ok(out)
}
