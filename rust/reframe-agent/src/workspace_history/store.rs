//! Read-only session discovery, sibling-worktree verification, exact ID lookup,
//! replay, and All-Projects destination handoff (T16).

use super::{
    archive::SelectionIdentity, trusted_transcript_path, validate_store_dir, HandoffPlan, HistoryFilter, HistoryScope,
    ReplayTranscript, SessionSummary, WorkspaceRelation,
};
use crate::{history::MAX_RECORD, process::worktree::run_git, worktree::project_row};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

const MAX_SCAN_FILES: usize = 4096;
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024 * 1024;
const MAX_TRANSCRIPT_ROWS: usize = 65_536;
const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_PROBE_OUTPUT_LIMIT: usize = 64 * 1024;
const PREVIEW_LIMIT: usize = 160;

pub(super) struct ParsedTranscript {
    pub(super) selection: Option<SelectionIdentity>,
    pub(super) checkout_state: Option<Value>,
    pub(super) id: Uuid,
    transcript_path: PathBuf,
    pub(super) provider: String,
    pub(super) recorded_cwd: PathBuf,
    created_at: Option<String>,
    updated_at: Option<String>,
    goal: Option<String>,
    title: Option<String>,
    preview: Option<String>,
    messages: Vec<Value>,
    pub(super) worktree_history: Vec<Value>,
}

pub(super) struct RepoClassifier<'a> {
    current_canonical: PathBuf,
    current_common_git: Option<PathBuf>,
    git_cache: HashMap<PathBuf, Option<PathBuf>>,
    cancel: &'a AtomicBool,
}

impl<'a> RepoClassifier<'a> {
    pub(super) fn new(current_root: &Path, cancel: &'a AtomicBool) -> Result<Self, String> {
        if !current_root.is_absolute() || !current_root.is_dir() {
            return Err("Current workspace must be an existing absolute directory".into());
        }
        let current_canonical =
            fs::canonicalize(current_root).map_err(|e| format!("Cannot resolve current workspace: {e}"))?;
        let current_common_git = resolve_common_git_dir(&current_canonical, cancel);
        Ok(Self {
            current_canonical,
            current_common_git,
            git_cache: HashMap::new(),
            cancel,
        })
    }

    pub(super) fn classify(&mut self, recorded_cwd: &Path) -> WorkspaceRelation {
        let canonical = fs::canonicalize(recorded_cwd).ok();
        if let Some(ref c) = canonical {
            if same_path(c, &self.current_canonical) {
                return WorkspaceRelation::CurrentWorkspace;
            }
        } else if same_path(recorded_cwd, &self.current_canonical) {
            return WorkspaceRelation::CurrentWorkspace;
        }
        let Some(ref current_git) = self.current_common_git else {
            return WorkspaceRelation::OtherProject;
        };
        let Some(target_canonical) = canonical else {
            return WorkspaceRelation::OtherProject;
        };
        let target_git = self
            .git_cache
            .entry(target_canonical.clone())
            .or_insert_with(|| resolve_common_git_dir(&target_canonical, self.cancel));
        if target_git.as_ref().is_some_and(|g| same_path(g, current_git)) {
            WorkspaceRelation::SiblingWorktree
        } else {
            WorkspaceRelation::OtherProject
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn resolve_common_git_dir(dir: &Path, cancel: &AtomicBool) -> Option<PathBuf> {
    if cancel.load(Ordering::Acquire) || !dir.is_dir() {
        return None;
    }
    let out = run_git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        true,
        GIT_PROBE_TIMEOUT,
        cancel,
        GIT_PROBE_OUTPUT_LIMIT,
    )
    .ok()?;
    if !out.success() {
        return None;
    }
    let raw = out.stdout_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        dir.join(candidate)
    };
    fs::canonicalize(resolved).ok()
}

pub(super) fn scope_matches(relation: WorkspaceRelation, scope: HistoryScope) -> bool {
    match scope {
        HistoryScope::CurrentWorkspace => relation == WorkspaceRelation::CurrentWorkspace,
        HistoryScope::VerifiedSiblings => {
            matches!(
                relation,
                WorkspaceRelation::CurrentWorkspace | WorkspaceRelation::SiblingWorktree
            )
        }
        HistoryScope::AllProjects => true,
    }
}

fn first_user_preview(message: &Value) -> Option<String> {
    if message["role"] != "user" {
        return None;
    }
    let raw = match &message["content"] {
        Value::String(s) => s.trim().to_owned(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let truncated: String = clean.chars().take(PREVIEW_LIMIT).collect();
    Some(truncated)
}

pub(super) fn read_transcript_readonly(
    path: &Path,
    expected_id: Uuid,
    collect_messages: bool,
) -> Result<ParsedTranscript, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("Transcript unavailable: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Transcript must be a regular file".into());
    }
    let file = File::open(path).map_err(|e| format!("Cannot open transcript: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut total_bytes = 0usize;
    let mut rows = 0usize;
    let mut revision = Sha256::new();
    let mut checkout_state = None;

    let mut provider: Option<String> = None;
    let mut recorded_cwd: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut created_at: Option<String> = None;
    let mut updated_at: Option<String> = None;
    let mut goal: Option<String> = None;
    let mut title = None;
    let mut preview: Option<String> = None;
    let mut messages = Vec::new();
    let mut worktree_history = Vec::new();
    let expected_id_str = expected_id.to_string();

    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("Failed reading transcript: {e}"))?;
        if n == 0 {
            break;
        }
        total_bytes += n;
        rows += 1;
        if total_bytes > MAX_TRANSCRIPT_BYTES
            || rows > MAX_TRANSCRIPT_ROWS
            || n as u64 > MAX_RECORD
            || line.last() != Some(&b'\n')
        {
            return Err("Partial or oversized session record".into());
        }
        revision.update(&line);
        let mut row: Value = serde_json::from_slice(&line).map_err(|e| format!("Invalid transcript JSON: {e}"))?;
        if row["sessionId"].as_str() != Some(expected_id_str.as_str()) {
            return Err("Transcript session ID mismatch".into());
        }
        if row["parentUuid"].as_str() != parent.as_deref() {
            return Err("Transcript lineage mismatch".into());
        }
        let row_provider = row["agentProvider"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Missing agentProvider")?;
        if let Some(ref existing) = provider {
            if existing != row_provider {
                return Err("Transcript provider mismatch".into());
            }
        } else {
            provider = Some(row_provider.to_owned());
        }
        let row_cwd = row["cwd"].as_str().filter(|s| !s.is_empty()).ok_or("Missing cwd")?;
        if let Some(ref existing) = recorded_cwd {
            if existing != row_cwd {
                return Err("Transcript workspace mismatch".into());
            }
        } else {
            recorded_cwd = Some(row_cwd.to_owned());
        }
        parent = Some(
            row["uuid"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("Missing record uuid")?
                .to_owned(),
        );
        if let Some(ts) = row["timestamp"].as_str().filter(|s| !s.is_empty()) {
            if created_at.is_none() {
                created_at = Some(ts.to_owned());
            }
            updated_at = Some(ts.to_owned());
        }
        if row["subtype"] == "agent_goal" || (row["subtype"] == "compact_boundary" && row.get("goal").is_some()) {
            goal = row["goal"].as_str().map(str::to_owned);
        }
        if let Some(saved) = row["customTitle"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            title = Some(saved.to_owned());
        }
        if let Some(raw) = row.get("agentWorktree") {
            checkout_state = Some(raw.clone());
            if let Some(wt) = project_row(raw) {
                worktree_history.push(wt);
            }
        }
        if row["subtype"] == "compact_boundary" {
            messages.clear();
        }
        if row["message"].is_object() {
            let system_context = row["type"] == "system";
            if !system_context && preview.is_none() {
                preview = first_user_preview(&row["message"]);
            }
            if collect_messages {
                let mut msg = row["message"].take();
                if let (Some(obj), Some(record_uuid)) = (msg.as_object_mut(), parent.as_deref()) {
                    // The embedded role is for the model; replay attributes the recorded system row.
                    if system_context {
                        obj.insert("role".into(), Value::String("system".into()));
                    }
                    obj.insert("uuid".into(), Value::String(record_uuid.to_owned()));
                    obj.insert("id".into(), Value::String(record_uuid.to_owned()));
                }
                messages.push(msg);
            } else {
                messages.push(Value::Null);
            }
        }
    }

    if parent.is_none() {
        return Err("Empty transcript".into());
    }

    Ok(ParsedTranscript {
        selection: SelectionIdentity::from_file(reader.get_ref(), path, format!("{:x}", revision.finalize())).ok(),
        checkout_state,
        id: expected_id,
        transcript_path: path.to_path_buf(),
        provider: provider.ok_or("Missing provider")?,
        recorded_cwd: PathBuf::from(recorded_cwd.ok_or("Missing cwd")?),
        created_at,
        updated_at,
        goal,
        title,
        preview,
        messages,
        worktree_history,
    })
}

fn to_summary(parsed: &ParsedTranscript, relation: WorkspaceRelation, selection_token: String) -> SessionSummary {
    SessionSummary {
        id: parsed.id,
        selection_token,
        transcript_path: parsed.transcript_path.clone(),
        provider: parsed.provider.clone(),
        recorded_cwd: parsed.recorded_cwd.clone(),
        relation,
        created_at: parsed.created_at.clone(),
        updated_at: parsed.updated_at.clone(),
        goal: parsed.goal.clone(),
        title: parsed.title.clone(),
        preview: parsed.preview.clone(),
        message_count: parsed.messages.len(),
        worktree: parsed.worktree_history.last().cloned(),
    }
}

fn matches_query(summary: &SessionSummary, needle: &str) -> bool {
    let q = needle.to_lowercase();
    let has = |s: &str| s.to_lowercase().contains(&q);
    has(&summary.id.to_string())
        || summary.title.as_deref().is_some_and(has)
        || has(&summary.recorded_cwd.to_string_lossy())
        || summary.goal.as_deref().is_some_and(has)
        || summary.preview.as_deref().is_some_and(has)
        || summary
            .worktree
            .as_ref()
            .and_then(|w| w["name"].as_str())
            .is_some_and(has)
        || summary
            .worktree
            .as_ref()
            .and_then(|w| w["branch"].as_str())
            .is_some_and(has)
}

/// Enumerate sessions from the trusted session store without acquiring any lock
/// or worktree lease. Defaults to `HistoryScope::VerifiedSiblings`.
pub fn list_sessions(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    cancel: &AtomicBool,
) -> Result<Vec<SessionSummary>, String> {
    list_visible_sessions(store_dir, current_root, filter, cancel, false)
}

pub(super) fn list_visible_sessions(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    cancel: &AtomicBool,
    archived: bool,
) -> Result<Vec<SessionSummary>, String> {
    if let Some(id) = filter.query.as_deref().and_then(|q| Uuid::parse_str(q.trim()).ok()) {
        return select_id(store_dir, current_root, filter, cancel, id, archived);
    }
    list_matching(store_dir, current_root, filter, cancel, None, archived)
}

/// Resolve an exact UUID or saved title, or list candidates for a bare command.
/// Match before applying offset and limit so duplicate titles remain pageable.
pub fn select_sessions(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    query: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<SessionSummary>, String> {
    let Some(query) = query.map(str::trim).filter(|s| !s.is_empty()) else {
        return list_sessions(store_dir, current_root, filter, cancel);
    };
    if let Ok(id) = Uuid::parse_str(query) {
        return select_id(store_dir, current_root, filter, cancel, id, false);
    }
    let title = query.to_lowercase();
    list_matching(store_dir, current_root, filter, cancel, Some(&title), false)
}

fn select_id(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    cancel: &AtomicBool,
    id: Uuid,
    archived: bool,
) -> Result<Vec<SessionSummary>, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    let found = find_visible_session_by_id(store_dir, current_root, id, filter.scope, cancel, archived)?;
    Ok(paginate(
        found.filter(|s| {
            filter
                .provider
                .as_ref()
                .is_none_or(|p| s.provider.eq_ignore_ascii_case(p))
        }),
        filter,
    ))
}

pub(super) fn branch_title_parts(
    store: &Path,
    source: &Path,
    source_id: Uuid,
    cancel: &AtomicBool,
) -> Result<(String, std::collections::HashSet<String>), String> {
    let base = read_transcript_readonly(source, source_id, false)
        .ok()
        .and_then(|parsed| parsed.preview)
        .filter(|s| !s.chars().any(char::is_control))
        .unwrap_or_else(|| "Conversation".into());
    let mut titles = std::collections::HashSet::new();
    let mut scanned = 0;
    for entry in fs::read_dir(store).map_err(|e| format!("Cannot read session store: {e}"))? {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        let path = entry.map_err(|e| format!("Cannot inspect session store: {e}"))?.path();
        let Some(id) = transcript_id(&path) else { continue };
        scanned += 1;
        if scanned > MAX_SCAN_FILES {
            return Err("Cannot verify a unique default branch name in this store; specify --name".into());
        }
        if let Ok(parsed) = read_transcript_readonly(&path, id, false) {
            if let Some(title) = parsed.title {
                titles.insert(title.to_lowercase());
            }
        }
    }
    Ok((base, titles))
}

fn transcript_id(path: &Path) -> Option<Uuid> {
    if path.extension()?.to_str()? != "jsonl" {
        return None;
    }
    Uuid::parse_str(path.file_stem()?.to_str()?).ok()
}

fn selection(parsed: &ParsedTranscript) -> (bool, String) {
    // Unverified/foreign markers never hide a transcript or authorize a write.
    parsed
        .selection
        .as_ref()
        .and_then(|identity| identity.visibility(&parsed.transcript_path).ok())
        .unwrap_or_default()
}

pub(super) fn list_matching(
    store_dir: &Path,
    current_root: &Path,
    filter: &HistoryFilter,
    cancel: &AtomicBool,
    exact_title: Option<&str>,
    archived: bool,
) -> Result<Vec<SessionSummary>, String> {
    let store = validate_store_dir(store_dir)?;
    let mut classifier = RepoClassifier::new(current_root, cancel)?;
    let entries = fs::read_dir(&store).map_err(|e| format!("Cannot read session store: {e}"))?;
    let query = filter.query.as_deref().map(str::trim).filter(|q| !q.is_empty());
    let exact_id = query.and_then(|q| Uuid::parse_str(q).ok());

    let mut results = Vec::new();
    let mut scanned = 0usize;
    for entry in entries {
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        let Some(id) = transcript_id(&path) else { continue };
        scanned += 1;
        if scanned > MAX_SCAN_FILES {
            if exact_title.is_some() {
                return Err("Cannot disambiguate this title in the session scan limit; use the session UUID".into());
            }
            break;
        }
        if exact_id.is_some_and(|wanted| wanted != id) {
            continue;
        }
        let Ok(parsed) = read_transcript_readonly(&path, id, false) else {
            continue;
        };
        let (hidden, token) = selection(&parsed);
        if hidden != archived {
            continue;
        }
        if exact_title.is_some_and(|title| parsed.title.as_ref().is_none_or(|t| t.to_lowercase() != title)) {
            continue;
        }
        if let Some(ref wanted_provider) = filter.provider {
            if !parsed.provider.eq_ignore_ascii_case(wanted_provider) {
                continue;
            }
        }
        let relation = classifier.classify(&parsed.recorded_cwd);
        if !scope_matches(relation, filter.scope) {
            continue;
        }
        let summary = to_summary(&parsed, relation, token);
        if exact_id.is_none() && query.is_some_and(|q| !matches_query(&summary, q)) {
            continue;
        }
        results.push(summary);
    }

    results.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
    Ok(paginate(results, filter))
}

fn paginate(results: impl IntoIterator<Item = SessionSummary>, filter: &HistoryFilter) -> Vec<SessionSummary> {
    let skipped = results.into_iter().skip(filter.offset);
    match filter.limit {
        Some(limit) if limit > 0 => skipped.take(limit).collect(),
        _ => skipped.collect(),
    }
}

/// Exact session ID lookup within the trusted session store, respecting `scope`.
pub fn find_session_by_id(
    store_dir: &Path,
    current_root: &Path,
    id: Uuid,
    scope: HistoryScope,
    cancel: &AtomicBool,
) -> Result<Option<SessionSummary>, String> {
    find_visible_session_by_id(store_dir, current_root, id, scope, cancel, false)
}

fn find_visible_session_by_id(
    store_dir: &Path,
    current_root: &Path,
    id: Uuid,
    scope: HistoryScope,
    cancel: &AtomicBool,
    archived: bool,
) -> Result<Option<SessionSummary>, String> {
    let path = trusted_transcript_path(store_dir, id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let mut classifier = RepoClassifier::new(current_root, cancel)?;
    let parsed = read_transcript_readonly(&path, id, false)?;
    let relation = classifier.classify(&parsed.recorded_cwd);
    if !scope_matches(relation, scope) {
        return Ok(None);
    }
    let (hidden, token) = selection(&parsed);
    if hidden != archived {
        return Ok(None);
    }
    Ok(Some(to_summary(&parsed, relation, token)))
}

/// Read-only replay of a transcript within `scope`. Acquires no `.lock` and no
/// worktree lease, and validates store/transcript on actual use.
pub fn replay_session(
    store_dir: &Path,
    current_root: &Path,
    id: Uuid,
    scope: HistoryScope,
    cancel: &AtomicBool,
) -> Result<ReplayTranscript, String> {
    let path = trusted_transcript_path(store_dir, id)?;
    let mut classifier = RepoClassifier::new(current_root, cancel)?;
    let parsed = read_transcript_readonly(&path, id, true)?;
    let relation = classifier.classify(&parsed.recorded_cwd);
    if !scope_matches(relation, scope) {
        return Err("Session is outside the selected workspace scope".into());
    }
    let summary = to_summary(&parsed, relation, String::new());
    Ok(ReplayTranscript {
        summary,
        messages: parsed.messages,
        worktree_history: parsed.worktree_history,
    })
}

/// Plan how a client should open a selected session (T16).
///
/// In `AllProjects` scope, any session outside `CurrentWorkspace` produces a
/// `SwitchDirectory` handoff with explicit destination and resume command,
/// never silently changing scope or emulating internal identity.
pub fn plan_handoff(summary: &SessionSummary, scope: HistoryScope) -> HandoffPlan {
    if scope == HistoryScope::AllProjects && summary.relation != WorkspaceRelation::CurrentWorkspace {
        // Copy handoff copies instructions, not a script containing transcript data.
        // The only executable line is constant; paths and IDs are entered as data.
        let display_path = |path: &Path| path.to_string_lossy().replace(char::is_control, "�");
        let command = format!(
            "\nManual instructions (not a script):\n\
             1. Close the original session. Open PowerShell in the recorded launch directory:\n\
                {cwd}\n\
             2. At the prompts enter the original provider and a full model ID for it.\n\
                Recorded provider: {provider:?}\n\
                Model: <MODEL_ID> (not recorded here; check the original session settings).\n\
                Original transcript: {transcript}\n\
             3. Run only the following line, then answer the prompts without surrounding quotes:\n\
             & reframe-agent.exe --provider (Read-Host 'Provider') --model (Read-Host 'Model ID') --resume (Read-Host 'Absolute original transcript path')",
            cwd = display_path(&summary.recorded_cwd),
            provider = summary.provider,
            transcript = display_path(&summary.transcript_path),
        );
        return HandoffPlan::SwitchDirectory {
            session_id: summary.id,
            destination: summary.recorded_cwd.clone(),
            command,
            is_same_repo_sibling: summary.relation == WorkspaceRelation::SiblingWorktree,
        };
    }
    HandoffPlan::InPlace {
        session_id: summary.id,
        transcript_path: summary.transcript_path.clone(),
        recorded_cwd: summary.recorded_cwd.clone(),
    }
}
