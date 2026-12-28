//! Thread facts after compaction and on demand (`thread_facts` MCP tool), plus role-gated management skill delivery.

mod format;
mod role;
mod skills;
mod store;
mod transcript;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::audit::{self, field};
use crate::tasks::{self, Tasks};

use self::format::{FactsInput, FACTS_NOTE_LIMIT};
use self::role::{Role, ThreadIdentity};
use self::skills::{AttachedStatus, SkillDoc, SkillRoots};
use self::transcript::{ClaudeSnapshot, SEED_READ_LIMIT, TAIL_READ_LIMIT};

/// Number of parallel `SessionStart` management-skill hook slots configured in `spawn_plan.rs`.
pub(crate) const SKILL_HOOK_SLOTS: usize = 6;
const BUNDLE_TTL: Duration = Duration::from_secs(5);
const DEFAULT_HOURS: u64 = 24;
const MAX_HOURS: u64 = 168;

struct CachedBundle {
    source: String,
    created: Instant,
    facts_note: Option<String>,
    skill_hooks: Vec<String>,
}

/// Host-side state for answering `SessionStart` (Claude/ChatGPT/agy) and `PreInvocation` (agy) hooks.
pub(crate) struct ThreadFacts {
    profile: PathBuf,
    /// One lock per thread: threads that start together do not wait for each other.
    bundles: Mutex<HashMap<String, Arc<Mutex<Option<CachedBundle>>>>>,
    seeding: Arc<Mutex<HashSet<String>>>,
}

impl ThreadFacts {
    pub(crate) fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            bundles: Mutex::default(),
            seeding: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Whether `ThreadFacts` should handle this non-agy hook event (leaving default `stage` recall to `stage::Recall`).
    pub(crate) fn handles_claude(&self, event: &str, payload: &Value) -> bool {
        if event != "SessionStart" || payload["reframe_agy"] == true {
            return false;
        }
        match payload["reframe_part"].as_str() {
            Some("facts") => payload["source"] == "compact",
            Some(part) if part.starts_with("skill-") => {
                matches!(
                    payload["source"].as_str(),
                    Some("compact" | "startup" | "resume" | "clear")
                )
            }
            _ => false,
        }
    }

    /// Answers a Claude/ChatGPT `SessionStart` hook for `reframe_part = "facts"` or `"skill-<n>"`.
    pub(crate) fn answer_claude(&self, id: &str, payload: &Value) -> Option<Value> {
        let part = payload["reframe_part"].as_str()?;
        let source = payload["source"].as_str()?;
        let transcript_path = payload["transcript_path"].as_str().filter(|s| !s.is_empty());
        let cwd = payload["cwd"].as_str().filter(|s| !s.is_empty());
        let now_ms = tasks::now_ms();

        let text = self.with_bundle(id, source, transcript_path, cwd, now_ms, |bundle| {
            if part == "facts" {
                bundle.facts_note.clone()
            } else if let Some(slot) = part.strip_prefix("skill-").and_then(|s| s.parse::<usize>().ok()) {
                bundle.skill_hooks.get(slot).cloned()
            } else {
                None
            }
        })?;
        Some(json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": text,
            }
        }))
    }

    /// Answers an agy `SessionStart` or `UserPromptSubmit` (`PreInvocation`) hook, merging any stage note into
    /// `additionalContexts` so `agyhook.rs` emits one `ephemeralMessage` per item.
    pub(crate) fn answer_agy(
        &self,
        id: &str,
        event: &str,
        payload: &Value,
        stage_note: Option<String>,
    ) -> Option<Value> {
        let transcript_path = payload["transcript_path"].as_str().filter(|s| !s.is_empty());
        let cwd = payload["cwd"].as_str().filter(|s| !s.is_empty());
        let now_ms = tasks::now_ms();

        if event == "SessionStart" {
            if let Some(tp) = transcript_path {
                store::remember_transcript(&self.profile, id, tp);
            }
            self.remember_place(id);
            let notes = build_agy_management_notes(&self.profile, id, cwd);
            return wrap_agy_notes(event, notes);
        }

        if event != "UserPromptSubmit" {
            return None;
        }

        let step = transcript_path.and_then(|p| crate::stage::latest_agy_checkpoint(Path::new(p)));
        // A conversation's checkpoint stays in its transcript: only one that was not there at the last look is new.
        let seen = store::read(&self.profile, id).ok()?.agy_checkpoint;
        let compacted = step.is_some() && seen.is_some_and(|s| s.step != step);
        if compacted || seen.is_none() {
            let _ = store::update(&self.profile, id, |log| {
                log.agy_checkpoint = Some(store::AgyCheckpoint { step });
            });
        }

        let mut notes: Vec<String> = stage_note.into_iter().collect();
        notes.extend(self.moved(id));
        if compacted {
            if let Ok((log, needs_seed)) = store::record_compaction(&self.profile, id, now_ms, transcript_path) {
                if needs_seed {
                    self.spawn_seed(id, transcript_path.map(PathBuf::from), true, now_ms);
                }
                let facts = build_facts_for_log(
                    &self.profile,
                    id,
                    true,
                    cwd,
                    &log,
                    None,
                    DEFAULT_HOURS,
                    now_ms,
                    &host_local_offset,
                );
                notes.push(facts);
                notes.extend(build_agy_management_notes(&self.profile, id, cwd));
            }
        }
        wrap_agy_notes(event, notes)
    }

    fn with_bundle<T>(
        &self,
        id: &str,
        source: &str,
        transcript_path: Option<&str>,
        cwd: Option<&str>,
        now_ms: i64,
        pick: impl FnOnce(&CachedBundle) -> Option<T>,
    ) -> Option<T> {
        let slot = Arc::clone(self.bundles.lock().ok()?.entry(id.to_owned()).or_default());
        let mut bundle = slot.lock().ok()?;
        if !bundle
            .as_ref()
            .is_some_and(|b| b.source == source && b.created.elapsed() < BUNDLE_TTL)
        {
            *bundle = Some(self.compute_claude_bundle(id, source, transcript_path, cwd, now_ms));
        }
        bundle.as_ref().and_then(pick)
    }

    /// Notes where a thread stands in the sidebar the first time it is seen, so that a later move is told.
    fn remember_place(&self, id: &str) {
        if store::read(&self.profile, id).is_ok_and(|log| log.listed.is_none()) {
            let _ = self.moved(id);
        }
    }

    /// The note for a thread that stands under another thread (or at the top level) since it was last told: once.
    /// Nothing the first time it is seen.
    pub(crate) fn moved(&self, id: &str) -> Option<String> {
        let threads = audit::read_threads(&self.profile).ok()?;
        let me = threads.iter().find(|t| field(t, "id") == id)?;
        let parent = role::parent_id(me);
        let before = store::read(&self.profile, id).ok()?.listed;
        if before.as_ref().is_some_and(|b| b.parent.as_deref() == parent) {
            return None;
        }
        let now = role::resolve(&self.profile, &threads, id);
        store::update(&self.profile, id, |log| {
            log.listed = Some(store::Listed {
                parent: parent.map(str::to_owned),
                parent_name: now.parent_name.clone(),
                role: now.role.label().to_owned(),
            });
        })
        .ok()?;
        let before = before?;
        let roots = SkillRoots::discover(now.provider == "gemini", now.folder.as_deref().map(Path::new));
        let disk_skills = skills::load_all(&roots);
        let had = skills::management_skills_for_role(&disk_skills, Role::from_label(&before.role));
        let mut new_skills = skills::management_skills_for_role(&disk_skills, now.role);
        new_skills.retain(|s| !had.iter().any(|h| h.name == s.name));
        let manager = field(audit::root_manager(&threads, me), "name");
        Some(format::render_moved(&before, &now, manager, &new_skills))
    }

    fn compute_claude_bundle(
        &self,
        id: &str,
        source: &str,
        transcript_path: Option<&str>,
        cwd: Option<&str>,
        now_ms: i64,
    ) -> CachedBundle {
        let is_compact = source == "compact";
        let log = if is_compact {
            match store::record_compaction(&self.profile, id, now_ms, transcript_path) {
                Ok((log, needs_seed)) => {
                    if needs_seed {
                        self.spawn_seed(id, transcript_path.map(PathBuf::from), false, now_ms);
                    }
                    log
                }
                Err(_) => store::ThreadLog::default(),
            }
        } else {
            if let Some(tp) = transcript_path {
                store::remember_transcript(&self.profile, id, tp);
            }
            store::read(&self.profile, id).unwrap_or_default()
        };

        self.remember_place(id);
        let threads = audit::read_threads(&self.profile).unwrap_or_default();
        let identity = role::resolve(&self.profile, &threads, id);
        let effective_cwd = cwd.or(identity.folder.as_deref()).map(Path::new);
        let roots = SkillRoots::discover(false, effective_cwd);
        let disk_skills = skills::load_all(&roots);

        let snapshot = if matches!(source, "compact" | "resume") {
            let path = transcript_path
                .map(PathBuf::from)
                .or_else(|| resolve_transcript_path(&identity, &log));
            path.as_deref()
                .map(|p| transcript::inspect_claude_transcript(p, TAIL_READ_LIMIT))
                .unwrap_or_default()
        } else {
            ClaudeSnapshot::default()
        };

        let attached_checked = check_attached(&snapshot.attached_skills, &disk_skills);

        let facts_note = if is_compact {
            let (count, last_five) = store::window_stats(&log.compactions, now_ms, DEFAULT_HOURS);
            let unlabelled = skills::unlabelled_must_invoke(&disk_skills);
            Some(format::render_facts(&FactsInput {
                identity: &identity,
                is_agy: false,
                hours: DEFAULT_HOURS,
                compaction_count: count,
                last_five_ms: &last_five,
                seeded: log.seeded,
                counting_since_ms: log.counting_since_ms,
                period_start: snapshot.period_start.as_ref(),
                attached_skills: &attached_checked,
                unlabelled_must_invoke: &unlabelled,
                local_offset: &host_local_offset,
            }))
        } else {
            None
        };

        let skill_hooks = build_claude_skill_hooks(
            identity.role,
            source,
            &disk_skills,
            &attached_checked,
            &snapshot.delivered_in_period,
        );

        CachedBundle {
            source: source.to_owned(),
            created: Instant::now(),
            facts_note,
            skill_hooks,
        }
    }

    fn spawn_seed(&self, id: &str, transcript: Option<PathBuf>, is_agy: bool, now_ms: i64) {
        let Some(path) = transcript else {
            return;
        };
        {
            let Ok(mut set) = self.seeding.lock() else {
                return;
            };
            if !set.insert(id.to_owned()) {
                return;
            }
        }
        let profile = self.profile.clone();
        let thread_id = id.to_owned();
        let seeding = Arc::clone(&self.seeding);
        std::thread::spawn(move || {
            let times = if is_agy {
                transcript::seed_agy_compactions(&path, SEED_READ_LIMIT)
            } else {
                transcript::seed_claude_compactions(&path, SEED_READ_LIMIT)
            };
            let _ = store::apply_seed(&profile, &thread_id, &times, now_ms);
            if let Ok(mut set) = seeding.lock() {
                set.remove(&thread_id);
            }
        });
    }
}

fn wrap_agy_notes(event: &str, notes: Vec<String>) -> Option<Value> {
    if notes.is_empty() {
        return None;
    }
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": notes[0],
            "additionalContexts": notes,
        }
    }))
}

fn check_attached(
    attached: &[(String, String)],
    disk_skills: &HashMap<String, SkillDoc>,
) -> Vec<(String, AttachedStatus)> {
    attached
        .iter()
        .map(|(name, content)| {
            let disk = disk_skills.get(&name.to_ascii_lowercase());
            (name.clone(), skills::compare_attached(content, disk))
        })
        .collect()
}

fn build_claude_skill_hooks(
    role: Role,
    source: &str,
    disk_skills: &HashMap<String, SkillDoc>,
    attached: &[(String, AttachedStatus)],
    delivered_in_period: &HashSet<(String, String)>,
) -> Vec<String> {
    let mgmt = skills::management_skills_for_role(disk_skills, role);
    let mut needed: Vec<&SkillDoc> = Vec::new();
    for skill in mgmt {
        let key = skill.name.to_ascii_lowercase();
        let already_attached = attached
            .iter()
            .any(|(n, st)| n.eq_ignore_ascii_case(&skill.name) && *st == AttachedStatus::Current);
        let already_delivered = source == "resume" && delivered_in_period.contains(&(key, skill.hash8.clone()));
        if already_attached || already_delivered {
            continue;
        }
        needed.push(skill);
    }
    if needed.len() <= SKILL_HOOK_SLOTS {
        needed.into_iter().map(format::render_claude_management_skill).collect()
    } else {
        let mut hooks: Vec<String> = needed[..SKILL_HOOK_SLOTS - 1]
            .iter()
            .map(|s| format::render_claude_management_skill(s))
            .collect();
        hooks.push(format::render_management_skill_pointers(
            &needed[SKILL_HOOK_SLOTS - 1..],
        ));
        hooks
    }
}

fn build_agy_management_notes(profile: &Path, id: &str, cwd: Option<&str>) -> Vec<String> {
    let threads = audit::read_threads(profile).unwrap_or_default();
    let identity = role::resolve(profile, &threads, id);
    let effective_cwd = cwd.or(identity.folder.as_deref()).map(Path::new);
    let roots = SkillRoots::discover(true, effective_cwd);
    let disk_skills = skills::load_all(&roots);
    let mgmt = skills::management_skills_for_role(&disk_skills, identity.role);
    if mgmt.is_empty() {
        return Vec::new();
    }
    // agy's ephemeralMessage/injectSteps text limit is not documented; name the files to read in full.
    vec![format::render_management_skill_pointers(&mgmt)]
}

#[allow(clippy::too_many_arguments)]
fn build_facts_for_log(
    profile: &Path,
    id: &str,
    is_agy: bool,
    cwd: Option<&str>,
    log: &store::ThreadLog,
    snapshot: Option<&ClaudeSnapshot>,
    hours: u64,
    now_ms: i64,
    local_offset: &dyn Fn(i64) -> i32,
) -> String {
    let threads = audit::read_threads(profile).unwrap_or_default();
    let identity = role::resolve(profile, &threads, id);
    let effective_cwd = cwd.or(identity.folder.as_deref()).map(Path::new);
    let roots = SkillRoots::discover(is_agy, effective_cwd);
    let disk_skills = skills::load_all(&roots);
    let attached_checked = snapshot
        .map(|s| check_attached(&s.attached_skills, &disk_skills))
        .unwrap_or_default();
    let unlabelled = skills::unlabelled_must_invoke(&disk_skills);
    let (count, last_five) = store::window_stats(&log.compactions, now_ms, hours);
    let note = format::render_facts(&FactsInput {
        identity: &identity,
        is_agy,
        hours,
        compaction_count: count,
        last_five_ms: &last_five,
        seeded: log.seeded,
        counting_since_ms: log.counting_since_ms,
        period_start: snapshot.and_then(|s| s.period_start.as_ref()),
        attached_skills: &attached_checked,
        unlabelled_must_invoke: &unlabelled,
        local_offset,
    });
    debug_assert!(note.chars().count() <= FACTS_NOTE_LIMIT);
    note
}

/// Resolves a thread's transcript file on disk from its saved hook path or provider + conversationId.
fn resolve_transcript_path(identity: &ThreadIdentity, log: &store::ThreadLog) -> Option<PathBuf> {
    if let Some(saved) = log.transcript_path.as_deref().map(PathBuf::from) {
        if saved.is_file() {
            return Some(saved);
        }
    }
    let cid = identity.conversation_id.as_deref()?;
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    if identity.provider == "gemini" {
        let agy_home = std::env::var_os("ANTIGRAVITY_CLI_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".gemini").join("antigravity-cli"));
        let path = PathBuf::from(reframe_services::spawn_plan::agy_transcript(
            &agy_home.to_string_lossy(),
            cid,
        ));
        return path.is_file().then_some(path);
    }
    let claude_home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    let projects = claude_home.join("projects");
    let filename = format!("{cid}.jsonl");
    let entries = std::fs::read_dir(projects).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let candidate = entry.path().join(&filename);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// MCP tool schema for `thread_facts` (description kept <= 400 characters).
pub(crate) fn tool() -> Value {
    json!({
        "name": "thread_facts",
        "description": "Return this thread's role, recent compactions, start size after compaction and attached-skill status for the last hours (default 24). Pass name to inspect a thread listed under you (a manager may inspect any thread below it).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Thread name to inspect (must be listed under you, or below you for a manager). Omit for this thread."
                },
                "hours": {
                    "type": "integer",
                    "description": "Period in hours to count compactions (default 24, 1 to 168)."
                }
            }
        }
    })
}

/// MCP dispatch helper so `threads.rs` stays under its file size limit.
pub(crate) fn call_mcp(tasks: Option<&Tasks>, arguments: &Value) -> Value {
    let (is_error, text) = match tasks {
        Some(tasks) => match call(tasks, arguments) {
            Ok(text) => (false, text),
            Err(text) => (true, text),
        },
        None => (true, "Reframe gave this thread no thread list.".to_owned()),
    };
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

pub(crate) fn call(tasks: &Tasks, arguments: &Value) -> Result<String, String> {
    let profile = tasks.dir.parent().unwrap_or(&tasks.dir);
    call_at(
        profile,
        &tasks.session_id,
        arguments,
        tasks::now_ms(),
        &host_local_offset,
    )
}

fn host_local_offset(ms: i64) -> i32 {
    reframe_conpty::local_offset_minutes(ms).unwrap_or(0)
}

fn call_at(
    profile: &Path,
    caller_id: &str,
    arguments: &Value,
    now_ms: i64,
    local_offset: &dyn Fn(i64) -> i32,
) -> Result<String, String> {
    let hours = match arguments.get("hours") {
        None | Some(Value::Null) => DEFAULT_HOURS,
        Some(v) => {
            let n = v
                .as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 1.0 && f.fract() == 0.0).map(|f| f as u64))
                .ok_or("hours must be a positive integer (1 to 168).")?;
            if !(1..=MAX_HOURS).contains(&n) {
                return Err(format!("hours must be between 1 and {MAX_HOURS}."));
            }
            n
        }
    };
    let threads = audit::read_threads(profile)?;
    let target_id = match arguments
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => caller_id.to_owned(),
        Some(name) => {
            let target = role::find_by_name(&threads, caller_id, name)?;
            let tid = field(target, "id");
            if !role::can_query(&threads, caller_id, tid) {
                return Err(format!(
                    "Refused: \"{name}\" is not listed under this thread (a manager may inspect any thread below it)."
                ));
            }
            tid.to_owned()
        }
    };

    let identity = role::resolve(profile, &threads, &target_id);
    let is_agy = identity.provider == "gemini";
    let mut log = store::read(profile, &target_id).unwrap_or_default();
    let transcript = resolve_transcript_path(&identity, &log);
    if !log.seeded {
        if let Some(path) = transcript.as_deref() {
            let times = if is_agy {
                transcript::seed_agy_compactions(path, SEED_READ_LIMIT)
            } else {
                transcript::seed_claude_compactions(path, SEED_READ_LIMIT)
            };
            if let Ok(updated) = store::apply_seed(profile, &target_id, &times, now_ms) {
                log = updated;
            }
        }
    }
    let snapshot = (!is_agy)
        .then(|| {
            transcript
                .as_deref()
                .map(|p| transcript::inspect_claude_transcript(p, TAIL_READ_LIMIT))
        })
        .flatten();
    Ok(build_facts_for_log(
        profile,
        &target_id,
        is_agy,
        identity.folder.as_deref(),
        &log,
        snapshot.as_ref(),
        hours,
        now_ms,
        local_offset,
    ))
}
