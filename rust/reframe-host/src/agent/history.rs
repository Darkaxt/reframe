//! Non-blocking read-only history list, replay, local redacted reports,
//! All-Projects handoff, and foreground-only exit preview (#402 T11/T16/T18).
mod archive;
mod replay;

use super::{Agents, Event, OpenSession};
use crate::host::Input;
use reframe_agent::workspace_history::{
    self, HandoffPlan, HistoryFilter, HistoryScope, ReportFormat, SessionSummary, WorkspaceRelation,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, TryLockError,
    },
};
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
const MAX_EVENT_BYTES: usize = 64 * 1024;
const MESSAGES_PAYLOAD_BUDGET: usize = MAX_EVENT_BYTES - 2048;
const DEFAULT_MESSAGE_LIMIT: usize = 50;
const MAX_MESSAGE_LIMIT: usize = 200;
const MESSAGE_PREVIEW_CHARS: usize = 120;

pub(super) fn parse_uuid(raw: &str) -> Result<Uuid, String> {
    let trimmed = raw.trim().strip_suffix(".jsonl").unwrap_or(raw.trim());
    Uuid::parse_str(trimmed).map_err(|_| format!("Invalid session UUID: {raw}"))
}

pub(super) fn bound_store(agents: &Agents, opened: &OpenSession, p: &Value) -> Result<PathBuf, String> {
    let store_dir = opened
        .path
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or("Session store unavailable")?
        .to_path_buf();
    let has_supplied_profile = matches!(p.get("profile"), Some(v) if !v.is_null());
    if agents.trusted_profile.is_some() || has_supplied_profile {
        let trusted = agents.validate_supplied_profile(p, false)?;
        let expected_store = super::checked_store_dir(&trusted)?;
        if expected_store != store_dir {
            return Err("Profile does not match the active session store".into());
        }
    }
    if let Some(cwd) = p["cwd"].as_str().filter(|s| !s.is_empty()) {
        if PathBuf::from(cwd) != opened.root {
            return Err("Workspace does not match the active session".into());
        }
    }
    Ok(store_dir)
}

pub(super) fn parse_scope(raw: Option<&str>) -> Result<HistoryScope, String> {
    match raw {
        None | Some("siblings") => Ok(HistoryScope::VerifiedSiblings),
        Some("current") => Ok(HistoryScope::CurrentWorkspace),
        Some("all") => Ok(HistoryScope::AllProjects),
        Some(other) => Err(format!("Unknown history scope: {other}")),
    }
}

fn bound_payload(value: Value) -> Result<Value, String> {
    let size = serde_json::to_vec(&value).map_err(|e| e.to_string())?.len();
    if size > MAX_EVENT_BYTES {
        return Err("Result too large for chat event; narrow the query or use the recovery CLI".into());
    }
    Ok(value)
}

fn relation_str(rel: WorkspaceRelation) -> &'static str {
    match rel {
        WorkspaceRelation::CurrentWorkspace => "current",
        WorkspaceRelation::SiblingWorktree => "sibling",
        WorkspaceRelation::OtherProject => "other",
    }
}

fn summary_json(s: &SessionSummary) -> Value {
    json!({
        "id": s.id.to_string(),
        "selectionToken": s.selection_token,
        "provider": s.provider,
        "recordedCwd": s.recorded_cwd,
        "relation": relation_str(s.relation),
        "createdAt": s.created_at,
        "updatedAt": s.updated_at,
        "title": s.title,
        "goal": s.goal,
        "preview": s.preview,
        "messageCount": s.message_count,
        "worktree": s.worktree,
    })
}

fn handoff_json(plan: &HandoffPlan) -> Value {
    match plan {
        HandoffPlan::InPlace {
            session_id,
            recorded_cwd,
            ..
        } => json!({
            "kind": "inPlace",
            "sessionId": session_id.to_string(),
            "recordedCwd": recorded_cwd,
        }),
        HandoffPlan::SwitchDirectory {
            session_id,
            destination,
            command,
            is_same_repo_sibling,
        } => json!({
            "kind": "switchDirectory",
            "sessionId": session_id.to_string(),
            "destination": destination,
            "command": command,
            "isSameRepoSibling": is_same_repo_sibling,
        }),
    }
}

fn compact_preview(content: &Value) -> String {
    let raw = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str().or_else(|| b["content"].as_str()))
            .collect::<Vec<_>>()
            .join(" "),
        other => other.to_string(),
    };
    let clean: String = raw
        .chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    let mut out = String::new();
    for (idx, ch) in trimmed.chars().enumerate() {
        if idx >= MESSAGE_PREVIEW_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn project_bounded_messages(messages: &[Value], offset: usize, limit: usize) -> (usize, Vec<Value>, bool) {
    let selectable: Vec<&Value> = messages
        .iter()
        .rev()
        .filter(|m| m["uuid"].as_str().is_some_and(|u| Uuid::parse_str(u).is_ok()))
        .collect();
    let total = selectable.len();
    let mut page = Vec::new();
    let mut used_bytes = 0usize;
    for msg in selectable.into_iter().skip(offset).take(limit) {
        let Some(uuid) = msg["uuid"].as_str() else {
            continue;
        };
        let item = json!({
            "id": uuid,
            "uuid": uuid,
            "role": msg["role"].as_str().unwrap_or("unknown"),
            "content": compact_preview(&msg["content"]),
        });
        let item_bytes = serde_json::to_vec(&item).map(|v| v.len() + 1).unwrap_or(0);
        if !page.is_empty() && used_bytes.saturating_add(item_bytes) > MESSAGES_PAYLOAD_BUDGET {
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        page.push(item);
    }
    let truncated = offset.saturating_add(page.len()) < total;
    (total, page, truncated)
}

fn run_action(
    store_dir: &Path,
    current_root: &Path,
    active_conversation: Option<Uuid>,
    action: &str,
    p: &Value,
) -> Result<Value, String> {
    let cancel = AtomicBool::new(false);
    let scope = parse_scope(p["scope"].as_str())?;
    let out = match action {
        "list" | "select" | "archived" => {
            let selecting = action == "select";
            let filter = HistoryFilter {
                scope,
                provider: p["provider"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                query: p[if selecting { "filterQuery" } else { "query" }]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                limit: p["limit"].as_u64().map(|n| n as usize),
                offset: p["offset"].as_u64().unwrap_or(0) as usize,
            };
            let sessions = if selecting {
                workspace_history::select_sessions(
                    store_dir,
                    current_root,
                    &filter,
                    replay::optional_str(p, "query")?,
                    &cancel,
                )?
            } else if action == "archived" {
                workspace_history::list_archived_sessions(store_dir, current_root, &filter, &cancel)?
            } else {
                workspace_history::list_sessions(store_dir, current_root, &filter, &cancel)?
            };
            let items: Vec<Value> = sessions.iter().map(summary_json).collect();
            json!({"kind": "list", "count": items.len(), "sessions": items})
        }
        "replay" => replay::run(store_dir, current_root, scope, p, &cancel)?,
        "messages" => {
            let id = match p["conversation"].as_str().filter(|s| !s.is_empty()) {
                Some(raw) => parse_uuid(raw)?,
                None => active_conversation.ok_or("Missing conversation")?,
            };
            let replay = workspace_history::replay_session(store_dir, current_root, id, scope, &cancel)?;
            let offset = p["offset"].as_u64().unwrap_or(0) as usize;
            let limit = p["limit"]
                .as_u64()
                .map(|n| (n as usize).clamp(1, MAX_MESSAGE_LIMIT))
                .unwrap_or(DEFAULT_MESSAGE_LIMIT);
            let (total, page, truncated) = project_bounded_messages(&replay.messages, offset, limit);
            json!({
                "kind": "messages",
                "conversation": id.to_string(),
                "total": total,
                "offset": offset,
                "limit": limit,
                "truncated": truncated,
                "messages": page,
            })
        }
        "report" => {
            let raw = p["conversation"].as_str().ok_or("Missing conversation")?;
            let id = parse_uuid(raw)?;
            let format = match p["format"].as_str().unwrap_or("markdown") {
                "json" => ReportFormat::Json,
                "markdown" | "md" => ReportFormat::Markdown,
                other => return Err(format!("Unsupported report format: {other}")),
            };
            let report = workspace_history::build_worktree_report(store_dir, current_root, id, scope, &cancel)?;
            let text = workspace_history::render_worktree_report(&report, format)?;
            let json_val: Value =
                serde_json::from_str(&workspace_history::render_worktree_report(&report, ReportFormat::Json)?)
                    .map_err(|e| e.to_string())?;
            json!({"kind": "report", "text": text, "report": json_val})
        }
        "handoff" => {
            let raw = p["conversation"].as_str().ok_or("Missing conversation")?;
            let id = parse_uuid(raw)?;
            let summary = workspace_history::find_session_by_id(store_dir, current_root, id, scope, &cancel)?
                .ok_or_else(|| format!("Session {raw} was not found in the selected scope"))?;
            handoff_json(&workspace_history::plan_handoff(&summary, scope))
        }
        "command" => {
            let args = p["args"].as_str().unwrap_or("");
            let output = workspace_history::run_history_command_host(store_dir, current_root, args, &cancel)?;
            let text = if matches!(output.json["kind"].as_str(), Some("replay" | "replaySelection")) {
                String::new()
            } else {
                output.text
            };
            json!({"kind": "command", "text": text, "data": output.json})
        }
        other => return Err(format!("Unknown history action: {other}")),
    };
    bound_payload(out)
}

pub(super) fn dispatch(
    agents: &Agents,
    conn: u64,
    id: String,
    instance: u64,
    p: &Value,
    inputs: UnboundedSender<Input>,
) -> Result<Value, String> {
    if p["interactive"] != true {
        return Err("History requests require an interactive foreground session".into());
    }
    let opened = agents
        .sessions
        .get(&id)
        .filter(|s| s.conn == conn && s.instance == instance)
        .ok_or("Stale session instance")?;
    let store_dir = bound_store(agents, opened, p)?;
    let action = p["action"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Missing action")?
        .to_owned();
    if !matches!(
        action.as_str(),
        "list"
            | "select"
            | "archived"
            | "archive"
            | "restore"
            | "replay"
            | "messages"
            | "report"
            | "handoff"
            | "command"
    ) {
        return Err(format!("Unknown history action: {action}"));
    }
    if matches!(action.as_str(), "replay" | "report" | "handoff") {
        let raw = p["conversation"].as_str().ok_or("Missing conversation")?;
        let _ = parse_uuid(raw)?;
    } else if action == "messages" {
        if let Some(raw) = p["conversation"].as_str().filter(|s| !s.is_empty()) {
            let _ = parse_uuid(raw)?;
        }
    }
    let _ = parse_scope(p["scope"].as_str())?;
    let active_conversation = opened
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| Uuid::parse_str(s).ok());
    let mutation = if matches!(action.as_str(), "archive" | "restore") {
        agents.validate_supplied_profile(p, false)?;
        let active = active_conversation.ok_or("Cannot verify the active conversation")?;
        let request = archive::request(p, Some(active), action == "archive")?;
        archive::reject_open(agents, request.id)?;
        Some(request)
    } else {
        None
    };
    let request_id = p["requestId"]
        .as_u64()
        .unwrap_or_else(|| NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed));
    let current_root = opened.root.clone();
    let generation = opened.generation.clone();
    let params = p.clone();
    std::thread::Builder::new()
        .name("agent-history".into())
        .spawn(move || {
            let outcome = match mutation {
                Some(request) => archive::run(&store_dir, &current_root, request, &generation),
                None => run_action(&store_dir, &current_root, active_conversation, &action, &params),
            };
            let (result, error) = match outcome {
                Ok(v) => (Some(v), None),
                Err(e) => (None, Some(e)),
            };
            let _ = inputs.send(Input::Agent(Event {
                turn: generation,
                conn,
                id,
                instance,
                data: json!({
                    "kind": "history",
                    "requestId": request_id,
                    "action": action,
                    "result": result,
                    "error": error,
                }),
                adopt: None,
            }));
        })
        .map_err(|e| e.to_string())?;
    Ok(json!({"pending": true, "requestId": request_id}))
}

pub(super) fn dispatch_exit_preview(
    agents: &Agents,
    conn: u64,
    id: String,
    instance: u64,
    p: &Value,
    inputs: UnboundedSender<Input>,
) -> Result<Value, String> {
    if p["interactive"] != true {
        return Err("Exit preview requires an interactive foreground session".into());
    }
    if agents.turns.contains_key(&id) {
        return Err("A turn is already running".into());
    }
    let opened = agents
        .sessions
        .get(&id)
        .filter(|s| s.conn == conn && s.instance == instance)
        .ok_or("Stale session instance")?;
    let _ = bound_store(agents, opened, p)?;
    let provider = Agents::provider(p)?;
    let editor_only = p["editorOnly"] == true;
    let request_id = p["requestId"]
        .as_u64()
        .unwrap_or_else(|| NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed));
    let lifecycle = opened.lifecycle.clone();
    let root = opened.root.clone();
    let path = opened.path.clone();
    let generation = opened.generation.clone();
    std::thread::Builder::new()
        .name("agent-exit-preview".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if generation.load(Ordering::Acquire) {
                    return Err("Stale session generation".into());
                }
                let mut life = match lifecycle.try_lock() {
                    Ok(guard) => guard,
                    Err(TryLockError::WouldBlock) => return Err("Session is busy".into()),
                    Err(TryLockError::Poisoned(_)) => {
                        return Err("Previous agent worker panicked; reopen the session".into());
                    }
                };
                if generation.load(Ordering::Acquire) {
                    return Err("Stale session generation".into());
                }
                let preview = |session: &reframe_agent::Session| {
                    if editor_only {
                        session.checked_editor_root().map(|dir| json!({"editorRoot": dir}))
                    } else {
                        Ok(session.worktree_exit_summary())
                    }
                };
                let result = if let Some(session) = life.prepared_session() {
                    preview(session)
                } else {
                    let session = life.resume_turn(&root, &path, provider, Arc::default())?;
                    let result = preview(&session);
                    life.retain_workspace(&session);
                    result
                };
                if generation.load(Ordering::Acquire) {
                    return Err("Stale session generation".into());
                }
                bound_payload(result?)
            }))
            .unwrap_or_else(|_| Err("Exit preview panicked".into()));
            if generation.load(Ordering::Acquire) {
                return;
            }
            let (result, error) = match outcome {
                Ok(v) => (Some(v), None),
                Err(e) => (None, Some(e)),
            };
            let _ = inputs.send(Input::Agent(Event {
                turn: generation,
                conn,
                id,
                instance,
                data: json!({
                    "kind": "exitPreview",
                    "requestId": request_id,
                    "result": result,
                    "error": error,
                }),
                adopt: None,
            }));
        })
        .map_err(|e| e.to_string())?;
    Ok(json!({"pending": true, "requestId": request_id}))
}
