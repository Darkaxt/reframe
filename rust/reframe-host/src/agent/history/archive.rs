//! Foreground-only archive requests. Never accept a store or active ID from the request.
use super::{parse_scope, parse_uuid, Agents};
use reframe_agent::workspace_history::{set_session_archived, ArchiveRequest};
use serde_json::{json, Value};
use std::{path::Path, sync::atomic::AtomicBool};
use uuid::Uuid;

pub(super) fn request(p: &Value, active_conversation: Option<Uuid>, archive: bool) -> Result<ArchiveRequest, String> {
    let scope = p["scope"].as_str().ok_or("Missing selected conversation scope")?;
    let id = parse_uuid(p["conversation"].as_str().ok_or("Missing selected conversation")?)?;
    let token = p["selectionToken"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Missing or invalid conversation selection token")?;
    if p["confirmed"] != true {
        return Err("Archive and restore require explicit confirmation".into());
    }
    Ok(ArchiveRequest {
        id,
        scope: parse_scope(Some(scope))?,
        selection_token: token.into(),
        active_conversation,
        archived: archive,
        confirmed: true,
    })
}

pub(super) fn reject_open(agents: &Agents, id: Uuid) -> Result<(), String> {
    if agents.sessions.values().any(|session| {
        session
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| Uuid::parse_str(s).ok())
            == Some(id)
    }) {
        return Err("The conversation is open in this host".into());
    }
    Ok(())
}

pub(super) fn run(store: &Path, root: &Path, request: ArchiveRequest, cancel: &AtomicBool) -> Result<Value, String> {
    set_session_archived(store, root, &request, cancel)?;
    Ok(json!({
        "kind": if request.archived { "archive" } else { "restore" },
        "conversation": request.id.to_string(),
        "archived": request.archived,
    }))
}
