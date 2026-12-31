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

pub(crate) const MAX_RECORD: u64 = 4 * 1024 * 1024;
const MAX_ACTIVE: usize = 8 * 1024 * 1024;

mod mutations;
pub(crate) mod snip;

pub(crate) use mutations::shell_edit;

pub struct History {
    snips: snip::Snips,
    mutations: mutations::Mutations,
    file: File,
    stage_identity: Option<reframe_stage::authority::FileIdentity>,
    stage_created: bool,
    pub(crate) lease: std::sync::Arc<File>,
    pub id: Uuid,
    pub goal: Option<String>,
    // Conversation checklists, not Reframe scheduler jobs. A snapshot travels
    // with its tool results so a fork or archive needs no second file.
    pub tasks: Value,
    pub todos: Value,
    lists_changed: bool,
    pub plan: crate::plan::Plan,
    pub(crate) worktree: crate::worktree::State,
    pub(super) parent: Option<String>,
    cwd: String,
    pub messages: Vec<Value>,
    pub bytes: usize,
    pub input_tokens: Option<u64>,
    budget: ContextBudget,
    pub(super) broken: bool,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// OpenClaude src/services/compact/autoCompact.ts, adapted to the agent's
// 8192-token generation cap. Estimates guide compaction, never the UI meter.
#[derive(Default)]
struct ContextBudget {
    text_bytes: usize,
    estimated_tokens: Option<u64>,
}
impl ContextBudget {
    fn observe(&mut self, message: &Value, size: usize, measured: Option<u64>) {
        let mut bytes = size;
        let mut images = 0;
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] == "image" && block["source"]["type"] == "base64" {
                bytes = bytes.saturating_sub(block["source"]["data"].as_str().map_or(0, str::len));
                images += 1;
            }
        }
        self.text_bytes += bytes;
        let delta = bytes.div_ceil(3) as u64 + images * 2048;
        if message["role"] == "assistant" {
            self.estimated_tokens = measured
                .map(|tokens| tokens.saturating_add(message["usage"]["output_tokens"].as_u64().unwrap_or(delta)));
        } else if let Some(tokens) = &mut self.estimated_tokens {
            *tokens = tokens.saturating_add(delta);
        }
    }

    fn due(&self, window: Option<u32>, fallback_bytes: usize) -> bool {
        let Some((window, tokens)) = window.zip(self.estimated_tokens) else {
            return self.text_bytes > fallback_bytes;
        };
        let effective = window.saturating_sub(8192).max(8192 + 13_000);
        let buffer = effective.saturating_sub(30_000).clamp(13_000, 30_000);
        tokens >= u64::from(effective - buffer)
    }
}

impl History {
    pub fn should_compact(&self, model: &str, fallback_bytes: usize) -> bool {
        // Leave room for one full record (including a 2 MiB image) and its request.
        self.bytes >= MAX_ACTIVE - MAX_RECORD as usize - 256 * 1024
            || self.messages.len() >= 4092
            || self.budget.due(crate::models::context(model), fallback_bytes)
    }
    pub fn open(path: &Path, cwd: &Path, provider: &str, resume: bool) -> Result<Self, String> {
        Self::open_owned(path, cwd, provider, resume, None)
    }
    pub(crate) fn open_owned(
        path: &Path,
        cwd: &Path,
        provider: &str,
        resume: bool,
        lease: Option<std::sync::Arc<File>>,
    ) -> Result<Self, String> {
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            return Err("Expected a UUID.jsonl session file".into());
        }
        let id = Uuid::parse_str(path.file_stem().and_then(|s| s.to_str()).unwrap_or_default())
            .map_err(|_| "Expected a UUID.jsonl session file")?;
        // The fresh flag records create_new on the data file, not existence before opening it.
        let stage_created = !resume && lease.is_none();
        let lease = if let Some(lease) = lease {
            lease
        } else {
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("lock"))
                .map_err(err)?;
            lock.try_lock_exclusive().map_err(|_| "Session is in use")?;
            std::sync::Arc::new(lock)
        };
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(!resume)
            .open(path)
            .map_err(err)?;
        // Failure of optional stage identity must never prevent an ordinary conversation.
        let stage_identity = crate::stage_session::identity::capture(&file, path).ok();
        let mut history = Self {
            file,
            stage_identity,
            stage_created,
            lease,
            id,
            parent: None,
            goal: None,
            tasks: Value::Null,
            todos: Value::Null,
            lists_changed: false,
            plan: Default::default(),
            worktree: crate::worktree::State::bind(id, path),
            cwd: cwd.display().to_string(),
            snips: Default::default(),
            mutations: Default::default(),
            messages: vec![],
            bytes: 0,
            input_tokens: None,
            budget: ContextBudget::default(),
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
                if let Some(plan) = row.get("agentPlan") {
                    history.plan = crate::plan::Plan::restore(plan)?;
                }
                if let Some(worktree) = row.get_mut("agentWorktree").map(Value::take) {
                    history.worktree.load(worktree);
                }
                if row["type"] == "assistant" {
                    history.plan.queried();
                }
                if let Some(mut lists) = row.get_mut("agentLists").map(Value::take) {
                    if !lists.is_object() || serde_json::to_vec(&lists).map_err(err)?.len() > 132 * 1024 {
                        return Err("Invalid checklist snapshot".into());
                    }
                    history.tasks = lists["tasks"].take();
                    history.todos = lists["todos"].take();
                }
                if row["subtype"] == "agent_goal" || row["subtype"] == "compact_boundary" && row.get("goal").is_some() {
                    history.goal = row["goal"].as_str().map(str::to_owned);
                }
                if row["subtype"] == "snip_boundary" {
                    history.project_snips(&row["snipMetadata"])?;
                    continue;
                }
                if row["subtype"] == "compact_boundary" {
                    history.snips = Default::default();
                    history.mutations.clear_pending();
                    history.messages.clear();
                    history.bytes = 0;
                    history.input_tokens = None;
                    history.budget = ContextBudget::default();
                }
                if row["message"].is_object() {
                    history.push(row["message"].take(), line.len())?;
                }
            }
            if history.parent.is_none() {
                return Err("Empty transcript".into());
            }
            history.recover_tools(provider)?;
        } else {
            history.append(provider, Value::Null, "init")?;
        }
        Ok(history)
    }

    pub(crate) fn stage_identity(&self) -> Result<&reframe_stage::authority::FileIdentity, String> {
        let identity = self
            .stage_identity
            .as_ref()
            .ok_or("The open history has no verified Windows file identity")?;
        crate::stage_session::identity::revalidate(&self.file, identity)?;
        Ok(identity)
    }

    pub(crate) fn take_stage_creation(&mut self) -> Result<(reframe_stage::authority::FileIdentity, File), String> {
        if !std::mem::take(&mut self.stage_created) {
            return Err("A resumed, imported or forked history cannot register a new stage writer".into());
        }
        self.stage_open_handle()
    }

    pub(crate) fn stage_open_handle(&self) -> Result<(reframe_stage::authority::FileIdentity, File), String> {
        Ok((self.stage_identity()?.clone(), self.file.try_clone().map_err(err)?))
    }

    fn recover_tools(&mut self, provider: &str) -> Result<(), String> {
        if let Some(last) = self.messages.last() {
            if last["role"] == "assistant"
                && last["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_use"))
            {
                // A lost interview response is never permission. Close a batch of interview calls, or
                // any batch with a worktree call: that one records its own effects, and its siblings
                // are reported as unknown. Other batches require inspection first.
                let worktree = |call: &Value| matches!(call["name"].as_str(), Some("EnterWorktree" | "ExitWorktree"));
                let interview = |call: &Value| {
                    matches!(
                        call["name"].as_str(),
                        Some("EnterPlanMode" | "ExitPlanMode" | "AskUserQuestion")
                    )
                };
                let transition = last["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|b| b["type"] == "tool_use" && worktree(b));
                let mut results = Vec::new();
                let mut ids = std::collections::HashSet::new();
                for call in last["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|b| b["type"] == "tool_use")
                {
                    let id = call["id"].as_str().unwrap_or_default();
                    if id.is_empty() || !ids.insert(id) || !transition && !interview(call) {
                        results.clear();
                        break;
                    }
                    let content = if worktree(call) {
                        self.worktree.interruption()
                    } else if !interview(call) {
                        let exec = if call["name"] == "Exec" {
                            " Exec approval and resolved executable are unknown."
                        } else {
                            ""
                        };
                        format!("Interrupted before a result was saved. It may have run, partly or fully; its effects are unknown.{exec} Nothing was replayed. Inspect the current state before doing it again.")
                    } else {
                        "Interview interrupted. No answer or approval recovered. Nothing replayed; inspect the saved draft before continuing.".into()
                    };
                    results.push(json!({"type":"tool_result","tool_use_id":id,"is_error":true,"content":content}));
                }
                if !results.is_empty() {
                    return self.append(provider, json!({"role":"user","content":results}), "");
                }
                let note = if last["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_use" && b["name"] == "Exec"))
                {
                    " Exec approval and resolved executable are unknown."
                } else {
                    ""
                };
                return Err(format!(
                    "Interrupted tool batch; inspect effects before continuing.{note} Nothing was replayed."
                ));
            }
        }
        Ok(())
    }

    /// Where the conversation was started. A worktree never changes it.
    pub(crate) fn launch_root(&self) -> &Path {
        Path::new(&self.cwd)
    }

    pub(crate) fn tracked_files(&self) -> impl Iterator<Item = &str> {
        self.mutations.tracked_files()
    }

    fn push(&mut self, mut message: Value, size: usize) -> Result<(), String> {
        self.bytes += size;
        if self.bytes > MAX_ACTIVE || self.messages.len() >= 4096 {
            return Err("Active context limit exceeded".into());
        }
        if message["role"] == "assistant" {
            self.input_tokens = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"]
                .into_iter()
                .filter_map(|key| message["usage"][key].as_u64())
                .try_fold(0_u64, u64::checked_add)
                .filter(|n| *n > 0 && *n <= i64::MAX as u64);
        }
        self.snips
            .record(self.parent.as_deref().ok_or("Missing message UUID")?, &message, size)?;
        self.mutations.observe(&message);
        self.budget.observe(&message, size, self.input_tokens);
        self.messages
            .push(json!({"role":message["role"].take(),"content":message["content"].take()}));
        Ok(())
    }

    pub fn save_checklist(&mut self, name: &str, next: Value) -> Result<(), String> {
        let current = if name == "TodoWrite" {
            &mut self.todos
        } else {
            &mut self.tasks
        };
        if *current != next {
            if serde_json::to_vec(&next).map_err(err)?.len() > 64 * 1024 {
                return Err("Checklist exceeds 64 KiB".into());
            }
            *current = next;
            self.lists_changed = true;
        }
        Ok(())
    }

    pub fn append(&mut self, provider: &str, mut message: Value, subtype: &str) -> Result<(), String> {
        if self.broken {
            return Err("Session requires reopening after a write failure".into());
        }
        let id = Uuid::new_v4().to_string();
        let compact = subtype == "compact_boundary";
        let worktree = subtype == "agent_worktree";
        let mut row = json!({"uuid":id,"parentUuid":self.parent,"sessionId":self.id.to_string(),"cwd":self.cwd,"timestamp":OffsetDateTime::now_utc().format(&Rfc3339).map_err(err)?,"isSidechain":false,"agentProvider":provider,"type":if subtype.is_empty(){message["role"].as_str().ok_or("Missing role")?}else{"system"}});
        if !subtype.is_empty() {
            row["subtype"] = json!(subtype);
        }
        // /clear drops the goal in the same record as the context. Ordinary compaction keeps an active one.
        if subtype == "agent_goal" || compact && self.goal.is_none() {
            row["goal"] = json!(self.goal);
        }
        if subtype == "snip_boundary" {
            row["snipMetadata"] = message;
        } else if worktree {
            row["agentWorktree"] = message;
        } else if !message.is_null() {
            if let Some(results) = message.as_object_mut().and_then(|map| map.remove("agentReviewResults")) {
                row["agentReviewResults"] = results;
            }
            if let Some(language) = message.as_object_mut().and_then(|map| map.remove("agentLanguage")) {
                row["agentLanguage"] = language;
            }
            row["message"] = message;
        }
        // A worktree row lands in the middle of a tool batch: plan and checklist
        // changes wait for the batch's own record, which can still roll them back.
        if self.plan.changed && !worktree {
            row["agentPlan"] = self.plan.snapshot();
        }
        if self.lists_changed && !worktree {
            row["agentLists"] = json!({"tasks":self.tasks,"todos":self.todos});
        }
        let mut data = serde_json::to_vec(&row).map_err(err)?;
        data.push(b'\n');
        if data.len() as u64 > MAX_RECORD
            || (!compact && !worktree && (self.bytes + data.len() > MAX_ACTIVE || self.messages.len() >= 4096))
        {
            return Err("Record exceeds active context limit; compact before continuing".into());
        }
        self.broken = true;
        self.file
            .write_all(&data)
            .and_then(|_| self.file.sync_data())
            .map_err(err)?;
        if row["type"] == "assistant" {
            self.plan.queried();
        }
        if !worktree {
            self.plan.changed = false;
            self.lists_changed = false;
        }
        self.parent = Some(id);
        if subtype == "snip_boundary" {
            self.project_snips(&row["snipMetadata"])?;
        }
        if compact {
            self.snips = Default::default();
            self.mutations.clear_pending();
            self.messages.clear();
            self.bytes = 0;
            self.input_tokens = None;
            self.budget = ContextBudget::default();
        }
        if row["message"].is_object() {
            self.push(row["message"].take(), data.len())?;
        }
        self.broken = false;
        Ok(())
    }
}

/// Import a stopped native session into a new UUID.jsonl. Historical calls are
/// context only; an incomplete batch is rejected rather than recovered or run.
pub fn import_native(source: &Path, destination: &Path, root: &Path, provider: &str) -> Result<(), String> {
    import_native_branch(source, destination, root, provider, None)
}

pub fn import_native_branch(
    source: &Path,
    destination: &Path,
    root: &Path,
    provider: &str,
    leaf: Option<Uuid>,
) -> Result<(), String> {
    let id = Uuid::parse_str(destination.file_stem().and_then(|s| s.to_str()).unwrap_or_default())
        .map_err(|_| "Expected a UUID.jsonl destination")?;
    if destination.extension().and_then(|s| s.to_str()) != Some("jsonl") {
        return Err("Expected a UUID.jsonl destination".into());
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1); // FILE_SHARE_READ only during both passes
    let file = options.open(source).map_err(err)?;
    if !file.metadata().map_err(err)?.is_file() {
        return Err("Expected a regular native transcript".into());
    }
    let (compacted, messages) = if let Some(leaf) = leaf {
        let branch = crate::native_branch::select(file, root, leaf)?;
        parse_native(branch.as_slice(), root)?
    } else {
        parse_native(BufReader::new(file), root)?
    };
    // Publish only after validating and writing the complete history. No replace,
    // even if another writer creates the destination during import.
    let temp = tempfile::NamedTempFile::new_in(parent).map_err(err)?;
    {
        let mut history = History {
            file: temp.as_file().try_clone().map_err(err)?,
            stage_identity: None,
            stage_created: false,
            lease: std::sync::Arc::new(temp.as_file().try_clone().map_err(err)?),
            id,
            goal: None,
            tasks: Value::Null,
            todos: Value::Null,
            lists_changed: false,
            plan: Default::default(),
            worktree: Default::default(),
            parent: None,
            cwd: root.display().to_string(),
            snips: Default::default(),
            mutations: Default::default(),
            messages: vec![],
            bytes: 0,
            input_tokens: None,
            budget: ContextBudget::default(),
            broken: false,
        };
        history.append(provider, Value::Null, "init")?;
        if compacted {
            history.append(provider, Value::Null, "compact_boundary")?;
        }
        for message in messages {
            history.append(provider, message, "")?;
        }
    }
    temp.persist_noclobber(destination).map_err(err)?;
    Ok(())
}

fn parse_native(mut reader: impl BufRead, root: &Path) -> Result<(bool, Vec<Value>), String> {
    use std::collections::HashSet;
    const MAX_SOURCE: usize = 64 * 1024 * 1024;
    let mut line = Vec::new();
    let mut total = 0;
    let mut rows = 0;
    let mut matched_workspace = false;
    let mut bytes = 0;
    let mut session = None;
    let mut parent = Value::Null;
    let mut seen = HashSet::new();
    let mut compacted = false;
    let mut needs_summary = false;
    let mut messages: Vec<Value> = Vec::new();
    loop {
        line.clear();
        let n = reader
            .by_ref()
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut line)
            .map_err(err)?;
        if n == 0 {
            break;
        }
        total += n;
        rows += 1;
        if total > MAX_SOURCE || rows > 65_536 || n as u64 > MAX_RECORD || line.last() != Some(&b'\n') {
            return Err("Partial or oversized native transcript".into());
        }
        let mut row: Value = serde_json::from_slice(&line).map_err(err)?;
        let kind = row["type"].as_str().ok_or("Missing native record type")?;
        if row.get("agentProvider").is_some() {
            return Err("Expected a native Claude Code transcript".into());
        }
        if row["isSidechain"] == true
            || matches!(
                kind,
                "summary"
                    | "custom-title"
                    | "auto-title"
                    | "progress"
                    | "file-history-snapshot"
                    | "queue-operation"
                    | "last-prompt"
                    | "tag"
                    | "permission-mode"
                    | "agent-name"
                    | "agent-color"
                    | "agent-setting"
                    | "ai-title"
                    | "pr-link"
                    | "token-usage"
            )
        {
            continue;
        }
        if let Some(cwd) = row.get("cwd") {
            if !root.is_absolute() || !cwd.as_str().is_some_and(|s| Path::new(s) == root) {
                return Err("Native workspace does not match requested root".into());
            }
            matched_workspace = true;
        }
        let sid = row["sessionId"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Invalid native session id")?;
        if *session.get_or_insert(sid) != sid {
            return Err("Mixed native sessions".into());
        }
        let uuid = row["uuid"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or("Invalid native record id")?;
        if seen.len() >= 65_536 || !seen.insert(uuid) {
            return Err("Too many or duplicate native record IDs".into());
        }
        let boundary = kind == "system" && row["subtype"] == "compact_boundary";
        let link = row.get("parentUuid").ok_or("Missing native parent link")?;
        if boundary {
            if !link.is_null()
                || needs_summary
                || row["compactMetadata"].get("preservedMessages").is_some()
                || row["compactMetadata"].get("preservedSegment").is_some()
                || (!row["logicalParentUuid"].is_null() && row["logicalParentUuid"] != parent)
            {
                return Err("Unsupported or ambiguous native compaction lineage".into());
            }
            compacted = true;
            needs_summary = true;
            bytes = 0;
            messages.clear();
            parent = row["uuid"].take();
            continue;
        }
        let kind = match kind {
            "user" => "user",
            "assistant" => "assistant",
            _ => return Err("Unsupported native record".into()),
        };
        if *link != parent || row["message"]["role"] != kind {
            return Err("Unsupported record or ambiguous native parent chain".into());
        }
        if needs_summary != (row["isCompactSummary"] == true) || (needs_summary && kind != "user") {
            return Err("Missing or misplaced native compaction summary".into());
        }
        needs_summary = false;
        let skip = kind == "assistant" && row["isApiErrorMessage"] == true;
        parent = row["uuid"].take();
        if skip {
            continue;
        }
        bytes += n;
        if bytes > MAX_ACTIVE || messages.len() >= 4095 {
            return Err("Native active context limit exceeded".into());
        }
        let content = row["message"]["content"].take();
        let blocks = match content {
            Value::String(text) => vec![json!({"type":"text","text":text})],
            Value::Array(blocks) => blocks,
            _ => return Err("Unsupported native message content".into()),
        };
        let mut normalized = Vec::new();
        for block in blocks {
            match (kind, block["type"].as_str()) {
                (_, Some("text")) if block["text"].is_string() => {
                    normalized.push(json!({"type":"text","text":block["text"]}));
                }
                // Bound to the original conversation; never transplant signatures.
                ("assistant", Some("thinking" | "redacted_thinking")) => {}
                ("assistant", Some("tool_use"))
                    if block["input"].is_object() && block["name"].as_str().is_some_and(|s| !s.is_empty()) =>
                {
                    normalized
                        .push(json!({"type":"tool_use","id":block["id"],"name":block["name"],"input":block["input"]}));
                }
                ("user", Some("tool_result"))
                    if block["content"].is_string()
                        || block["content"]
                            .as_array()
                            .is_some_and(|bs| bs.iter().all(|b| b["type"] == "text" && b["text"].is_string())) =>
                {
                    if block.get("is_error").is_some_and(|v| !v.is_boolean()) {
                        return Err("Invalid native tool result status".into());
                    }
                    let content = match block["content"].as_array() {
                        Some(bs) => Value::Array(bs.iter().map(|b| json!({"type":"text","text":b["text"]})).collect()),
                        None => block["content"].clone(),
                    };
                    normalized.push(json!({"type":"tool_result","tool_use_id":block["tool_use_id"],"content":content,"is_error":block["is_error"].as_bool().unwrap_or(false)}));
                }
                _ => return Err("Unsupported native content block".into()),
            }
        }
        if normalized.is_empty() {
            if kind == "assistant" {
                continue;
            }
            return Err("Empty native user message".into());
        }
        if row["isCompactSummary"] == true {
            if !normalized.iter().all(|block| block["type"] == "text") {
                return Err("Expected text-only native compaction summary".into());
            }
            normalized.insert(0, json!({"type":"text","text":"Historical model-generated context from native compaction, not a fresh user request or authorization."}));
        }
        // Claude Code may store individual assistant blocks and parallel tool
        // results on separate lines. Group adjacent same-role fragments.
        if let Some(last) = messages.last_mut().filter(|last| last["role"] == kind) {
            last["content"].as_array_mut().unwrap().extend(normalized);
        } else {
            messages.push(json!({"role":kind,"content":normalized}));
        }
    }
    if !matched_workspace {
        return Err("Native transcript has no workspace binding".into());
    }
    if needs_summary || messages.first().is_none_or(|m| m["role"] != "user") {
        return Err("No complete active native conversation".into());
    }
    let mut pending = HashSet::new();
    let mut used = HashSet::new();
    for message in &messages {
        let mut saw_text = false;
        for block in message["content"].as_array().unwrap() {
            match block["type"].as_str() {
                Some("tool_use") => {
                    let id = block["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("Missing native tool call ID")?;
                    if !used.insert(id) {
                        return Err("Duplicate native tool call ID".into());
                    }
                    pending.insert(id);
                }
                Some("tool_result") => {
                    if saw_text || !block["tool_use_id"].as_str().is_some_and(|id| pending.remove(id)) {
                        return Err("Unpaired native tool result".into());
                    }
                }
                _ if message["role"] == "user" && !pending.is_empty() => {
                    return Err("Incomplete native tool batch".into());
                }
                Some("text") => saw_text = true,
                _ => {}
            }
        }
        if message["role"] == "user" && !pending.is_empty() {
            return Err("Incomplete native tool batch".into());
        }
    }
    if !pending.is_empty() {
        return Err("Interrupted native tool batch; nothing was replayed".into());
    }
    Ok((compacted, messages))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_bytes_do_not_force_a_summary_before_the_model_sees_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{}.jsonl", Uuid::new_v4()));
        let mut h = History::open(&path, dir.path(), "chatgpt", false).unwrap();
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[],"usage":{"input_tokens":1200,"output_tokens":80}}),
            "",
        )
        .unwrap();
        h.append(
            "chatgpt",
            json!({"role":"user","content":[{"type":"image","source":{"type":"base64","data":"A".repeat(500_000)}}]}),
            "",
        )
        .unwrap();
        assert!(!h.should_compact("unknown", 480_000));
        drop(h);
        let mut h = History::open(&path, dir.path(), "chatgpt", true).unwrap();
        assert!(!h.should_compact("gpt-5.6-sol", 480_000));
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[],"usage":{"input_tokens":230_000,"cache_read_input_tokens":4000}}),
            "",
        )
        .unwrap();
        assert!(h.should_compact("gpt-5.6-sol", 480_000));
        h.append(
            "chatgpt",
            json!({"role":"user","content":"summary"}),
            "compact_boundary",
        )
        .unwrap();
        assert!(!h.should_compact("gpt-5.6-sol", 480_000));
    }

    fn native_fixture(root: &Path) -> Vec<Value> {
        let mut rows: Vec<Value> = include_str!("../../../fixtures/formats/claude/transcript.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        rows[0]["cwd"] = json!(root.display().to_string());
        rows
    }

    fn native_jsonl(rows: &[Value]) -> String {
        rows.iter().map(|row| format!("{row}\n")).collect()
    }

    #[test]
    fn imports_native_compaction_without_overwriting_source_or_destination() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = root.join("native.jsonl");
        let destination = root.join(format!("{}.jsonl", Uuid::new_v4()));
        let data = native_jsonl(&native_fixture(root));
        std::fs::write(&source, &data).unwrap();
        import_native(&source, &destination, root, "chatgpt").unwrap();
        let saved = std::fs::read_to_string(&destination).unwrap();
        assert!(saved.contains("compact_boundary"));
        assert!(!saved.contains("Read the sample inventory"));
        assert!(import_native(&source, &destination, root, "chatgpt").is_err());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), saved);
        assert_eq!(std::fs::read_to_string(&source).unwrap(), data);
        let h = History::open(&destination, root, "chatgpt", true).unwrap();
        assert_eq!(h.messages.len(), 1);
        assert!(h.messages[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not a fresh user request"));
        assert_eq!(
            h.messages[0]["content"][1]["text"],
            "The sample inventory contains three blue tiles."
        );
    }

    #[test]
    fn pairs_native_chunks_and_rejects_incomplete_ambiguous_or_mismatched_imports() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rows = native_fixture(root);
        let data = native_jsonl(&rows[..4]);
        let (_, messages) = parse_native(data.as_bytes(), root).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages[1]["content"][1]["id"],
            messages[2]["content"][0]["tool_use_id"]
        );
        assert!(parse_native(data.as_bytes(), &root.join("other")).is_err());
        assert!(parse_native(data.trim_end().as_bytes(), root).is_err());
        let source = root.join("native.jsonl");
        let destination = root.join(format!("{}.jsonl", Uuid::new_v4()));
        std::fs::write(&source, native_jsonl(&rows[..3])).unwrap();
        assert!(import_native(&source, &destination, root, "chatgpt").is_err());
        assert!(!destination.exists());
        let mut fork = rows[..4].to_vec();
        fork[3]["parentUuid"] = rows[1]["uuid"].clone();
        assert!(parse_native(native_jsonl(&fork).as_bytes(), root).is_err());
    }

    #[test]
    fn explicit_leaf_relinks_preserved_tools_without_importing_the_other_branch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = root.join("native.jsonl");
        let dest = root.join(format!("{}.jsonl", Uuid::new_v4()));
        let mut rows = native_fixture(root);
        let leaf = Uuid::new_v4();
        let mut selected = rows[8].clone();
        selected["uuid"] = json!(leaf.to_string());
        selected["isApiErrorMessage"] = json!(false);
        selected["message"]["content"][0]["text"] = json!("chosen reply");
        rows[8]["isApiErrorMessage"] = json!(false);
        rows[5]["compactMetadata"]["preservedSegment"] =
            json!({"anchorUuid":rows[6]["uuid"],"headUuid":rows[1]["uuid"],"tailUuid":rows[3]["uuid"]});
        rows.push(selected);
        let data = native_jsonl(&rows);
        std::fs::write(&source, &data).unwrap();
        import_native_branch(&source, &dest, root, "chatgpt", Some(leaf)).unwrap();
        let h = History::open(&dest, root, "chatgpt", true).unwrap();
        assert_eq!(h.messages.len(), 4);
        assert_eq!(h.messages[1]["content"][1]["type"], "tool_use");
        assert_eq!(h.messages[2]["content"][0]["content"], "Three blue tiles.");
        assert_eq!(h.messages[3]["content"][0]["text"], "chosen reply");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), data);
        rows[5]["compactMetadata"]["preservedSegment"]["headUuid"] = json!(leaf.to_string());
        std::fs::write(&source, native_jsonl(&rows)).unwrap();
        let bad = root.join(format!("{}.jsonl", Uuid::new_v4()));
        assert!(import_native_branch(&source, &bad, root, "chatgpt", Some(leaf)).is_err());
        assert!(!bad.exists());
    }

    #[test]
    fn interrupted_review_restores_only_the_synced_draft_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{}.jsonl", Uuid::new_v4()));
        let mut h = History::open(&path, dir.path(), "chatgpt", false).unwrap();
        h.plan.transition(true);
        h.append("chatgpt", json!({"role":"user","content":"review"}), "")
            .unwrap();
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[{"type":"tool_use","id":"pending","name":"ExitPlanMode","input":{}}]}),
            "",
        )
        .unwrap();
        h.plan.save("Saved\n").unwrap();
        h.append("chatgpt", Value::Null, "agent_plan").unwrap();
        drop(h);
        for _ in 0..2 {
            let h = History::open(&path, dir.path(), "chatgpt", true).unwrap();
            assert!(h.plan.active);
            assert_eq!(h.plan.text, "Saved\n");
            assert_eq!(h.messages.len(), 3);
            assert_eq!(h.messages[2]["content"][0]["tool_use_id"], "pending");
            assert_eq!(h.messages[2]["content"][0]["is_error"], true);
        }
    }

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
