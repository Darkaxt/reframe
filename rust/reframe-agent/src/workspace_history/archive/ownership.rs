//! Passive archive ownership checks against the original profile and transcript snapshot.
use super::{check_cancel, io_error, open_regular};
use crate::stage_session::WindowsIdentityObserver;
use reframe_stage::authority::{FileIdentity, IdentityObserver, SessionRegistration};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    path::Path,
    sync::atomic::AtomicBool,
};
use uuid::Uuid;

const MAX_RECORD: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;

pub(super) fn checkout_clear(row: Option<&Value>, id: Uuid, file: &FileIdentity) -> bool {
    let Some(row) = row else { return true };
    let Ok(bound) = serde_json::from_value::<FileIdentity>(row["transcript"].clone()) else {
        return false;
    };
    row["version"] == 1
        && row["conversation_id"] == id.to_string()
        && bound.same_object(file)
        && bound.canonical_path == file.canonical_path
        && !bound.is_reparse_point
        && row.get("operation").is_some_and(Value::is_null)
        && row.get("active").is_some_and(Value::is_null)
        && row["retained"].as_array().is_some_and(Vec::is_empty)
}

/// Pin the roster until the operation finishes. Standalone's exact default store
/// cannot be a stage original; arbitrary custom transcript folders are not trusted.
pub(super) fn check_profile(store: &Path, id: Uuid, cancel: &AtomicBool) -> Result<Option<File>, String> {
    if store.file_name().and_then(|n| n.to_str()) != Some("agent-sessions") {
        let home = std::env::var_os("USERPROFILE").ok_or("Cannot verify the standalone session store")?;
        let default = Path::new(&home).join(".reframe-agent").join("sessions");
        return standalone_store(store, &default).map(|()| None);
    }
    let profile = store.parent().ok_or("Missing original profile")?;
    let roster = open_regular(&profile.join("threads.json"))?;
    let mut data = read_json(&roster)?;
    if let Some(threads) = data.get_mut("threads") {
        data = threads.take();
    }
    let rows = match data {
        Value::Array(rows) => rows,
        Value::Object(rows) => rows.into_values().collect(),
        _ => return Err("Cannot verify the original Reframe roster".into()),
    };
    let mut threads = HashSet::new();
    let mut owner = None;
    for row in &rows {
        let thread = row["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Invalid Reframe roster ID")?;
        if !threads.insert(thread) {
            return Err("The Reframe roster has ambiguous thread IDs".into());
        }
        if row["conversationId"].as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(id)
            && (row["status"] != "ended" || !row["pid"].is_null() || owner.replace(thread).is_some())
        {
            return Err("The conversation is active or has ambiguous roster ownership".into());
        }
    }
    let stages = profile.join("stages");
    scan_json(&stages.join("authority"), cancel, |_, entry| {
        let registration: SessionRegistration = serde_json::from_value(entry).map_err(io_error)?;
        if Uuid::parse_str(&registration.conversation_id).map_err(io_error)? == id
            || owner == Some(registration.thread_id.as_str())
        {
            return Err("The conversation has a stage registration or recovery lease".into());
        }
        Ok(())
    })?;
    scan_json(&stages, cancel, |thread, entry| {
        let record: reframe_stage::record::Record = serde_json::from_value(entry.clone()).map_err(io_error)?;
        if owner == Some(thread)
            || (!threads.contains(thread) && (!entry["session_owner"].is_null() || !record.pending.is_empty()))
        {
            return Err("Cannot exclude a stage binding or pending stage work for this conversation".into());
        }
        Ok(())
    })?;
    Ok(Some(roster))
}

pub(super) fn standalone_store(store: &Path, default: &Path) -> Result<(), String> {
    if WindowsIdentityObserver
        .observe(default)
        .is_ok_and(|id| id.canonical_path == store)
    {
        Ok(())
    } else {
        Err("Cannot verify the original Reframe session store; custom transcript folders are read-only here".into())
    }
}

fn scan_json(
    dir: &Path,
    cancel: &AtomicBool,
    mut inspect: impl FnMut(&str, Value) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(parent) = dir.parent() {
        if !existing_dir(parent)? {
            return Ok(());
        }
    }
    if !existing_dir(dir)? {
        return Ok(());
    }
    for (count, entry) in fs::read_dir(dir).map_err(io_error)?.enumerate() {
        check_cancel(cancel)?;
        if count >= MAX_ENTRIES {
            return Err("Cannot verify stage ownership inside the scan limit".into());
        }
        let path = entry.map_err(io_error)?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            let thread = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("Invalid stage record name")?;
            inspect(thread, read_json(&open_regular(&path)?)?)?;
        }
    }
    Ok(())
}

fn existing_dir(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(e)),
        Ok(meta) if meta.is_dir() => {
            WindowsIdentityObserver.observe(path)?;
            Ok(true)
        }
        Ok(_) => Err("Expected an ordinary stage directory".into()),
    }
}

fn read_json(file: &File) -> Result<Value, String> {
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err("Archive ownership input exceeded its size limit".into());
    }
    serde_json::from_slice(&bytes).map_err(io_error)
}
