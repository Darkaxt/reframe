//! Thread facts after compaction and on demand (`thread_facts` MCP tool), plus role-gated management skill delivery.

mod format;
mod role;
mod skills;
mod store;
mod transcript;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::audit::{self, field};
use crate::tasks::{self, Tasks};

pub(crate) use self::format::format_number;
use self::format::{FactsInput, CLAUDE_HOOK_TEXT_LIMIT, FACTS_NOTE_LIMIT, POINTERS_LIMIT};
use self::role::ThreadIdentity;
pub(crate) use self::role::{resolve as resolve_role, Role};
use self::skills::{AttachedStatus, SkillDoc, SkillRoots};
pub(crate) use self::store::{exclusive, replace};
use self::transcript::{ClaudeSnapshot, Seed, SkillCopy, SEED_READ_LIMIT, TAIL_READ_LIMIT};

/// Number of parallel `SessionStart` management-skill hook slots configured in `spawn_plan.rs`.
pub(crate) const SKILL_HOOK_SLOTS: usize = 6;
const BUNDLE_TTL: Duration = Duration::from_secs(5);
/// The most text one hook of a Claude or ChatGPT thread may give.
pub(crate) const HOOK_TEXT_LIMIT: usize = CLAUDE_HOOK_TEXT_LIMIT;
/// Two lists of skill files share one hook.
const LIST_LIMIT: usize = CLAUDE_HOOK_TEXT_LIMIT / 2 - 1;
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
    /// Whether the compaction a thread's client announced last is its own doing (true) or was asked for.
    announced: Mutex<HashMap<String, bool>>,
}

impl ThreadFacts {
    pub(crate) fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            bundles: Mutex::default(),
            seeding: Arc::new(Mutex::new(HashSet::new())),
            announced: Mutex::default(),
        }
    }

    /// Claude Code's PreCompact hook: only it says in time why the thread is compacted. Not a subagent's.
    pub(crate) fn compacting(&self, id: &str, payload: &Value) {
        if payload["agent_id"].is_string() {
            return;
        }
        if let Ok(mut announced) = self.announced.lock() {
            announced.insert(id.to_owned(), payload["trigger"] == "auto");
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
            let notes = Scene::new(&self.profile, id, true, cwd).agy_management_notes();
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
        notes.extend(self.moved(id, CLAUDE_HOOK_TEXT_LIMIT));
        if compacted {
            if let Ok((log, needs_seed)) = store::record_compaction(&self.profile, id, now_ms, transcript_path) {
                if needs_seed {
                    self.spawn_seed(id, transcript_path.map(PathBuf::from), true, now_ms);
                }
                let scene = Scene::new(&self.profile, id, true, cwd);
                notes.push(scene.facts(&log, None, true, DEFAULT_HOURS, now_ms, &host_local_offset));
                notes.extend(scene.agy_management_notes());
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
            let _ = self.moved(id, 0);
        }
    }

    /// The note for a thread that stands under another thread (or at the top level) since it was last told: once.
    /// Nothing the first time it is seen. At most `room` characters.
    pub(crate) fn moved(&self, id: &str, room: usize) -> Option<String> {
        let threads = audit::read_threads(&self.profile).ok()?;
        let me = threads.iter().find(|t| field(t, "id") == id)?;
        let parent = role::parent_id(me);
        let log = store::read(&self.profile, id).ok()?;
        let before = log.listed.clone();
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
        let is_agy = now.provider == "gemini";
        let mut scene = Scene::new(&self.profile, id, is_agy, None);
        let snapshot = resolve_transcript_path(&now, &log)
            .filter(|_| !is_agy)
            .map(|p| transcript::inspect_claude_transcript(&p, TAIL_READ_LIMIT))
            .unwrap_or_default();
        scene.note_opened(&snapshot);
        // Not what its former role had: a skill of both may have changed since the thread read it.
        let mut missing = scene.management();
        if !is_agy {
            let held = scene.compare(&snapshot.skills);
            scene.hold(&held, &[]);
            missing.retain(|s| !has_current(&held, s) && !was_delivered(&snapshot, s));
        }
        let manager = field(audit::root_manager(&threads, me), "name");
        let note = format::render_moved(
            &before,
            &now,
            manager,
            &missing,
            (!is_agy).then_some(room),
            &scene.list_file(),
        );
        scene.write_list_named_in([&note]);
        Some(note)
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
        let mut scene = Scene::new(&self.profile, id, false, cwd);
        let by_itself = is_compact && self.announced.lock().is_ok_and(|mut a| a.remove(id) == Some(true));
        let mut snapshot = if matches!(source, "compact" | "resume") {
            let path = transcript_path
                .map(PathBuf::from)
                .or_else(|| resolve_transcript_path(&scene.identity, &log));
            path.as_deref()
                .map(|p| transcript::inspect_claude_transcript(p, TAIL_READ_LIMIT))
                .unwrap_or_default()
        } else {
            ClaudeSnapshot::default()
        };
        if by_itself {
            snapshot.compacted_by_itself(now_ms);
        }
        scene.note_opened(&snapshot);
        let facts_note =
            is_compact.then(|| scene.facts(&log, Some(&snapshot), true, DEFAULT_HOURS, now_ms, &host_local_offset));
        let skill_hooks = scene.claude_skill_hooks(source, &snapshot);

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
            let seed = read_seed(&path, is_agy, u64::MAX, now_ms);
            let _ = store::apply_seed(&profile, &thread_id, &seed, now_ms);
            if let Ok(mut set) = seeding.lock() {
                set.remove(&thread_id);
            }
        });
    }
}

/// The file of a skill installed for the user in Claude Code's folder.
pub(crate) fn user_skill(name: &str) -> Option<PathBuf> {
    let file = SkillRoots::discover(false, None)
        .user_skills_dir?
        .join(name)
        .join("SKILL.md");
    file.is_file().then_some(file)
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

/// The compactions in the thread's transcript over the time that is kept.
fn read_seed(transcript: &Path, is_agy: bool, limit: u64, now_ms: i64) -> Seed {
    let horizon = now_ms.saturating_sub(store::RETENTION_MS);
    if is_agy {
        transcript::seed_agy_compactions(transcript, limit, horizon)
    } else {
        transcript::seed_claude_compactions(transcript, limit, horizon)
    }
}

type Compared = Vec<(String, AttachedStatus)>;

fn has_current(held: &Compared, skill: &SkillDoc) -> bool {
    held.iter()
        .any(|(name, status)| *status == AttachedStatus::Current && name.eq_ignore_ascii_case(&skill.name))
}

/// Whether Reframe gave the thread this version since its last compaction.
fn was_delivered(snapshot: &ClaudeSnapshot, skill: &SkillDoc) -> bool {
    let key = (skill.name.to_ascii_lowercase(), skill.hash8.clone());
    snapshot.delivered_in_period.contains(&key)
}

/// A thread's role and the skills it can use, for the texts it is given.
struct Scene {
    profile: PathBuf,
    id: String,
    is_agy: bool,
    identity: ThreadIdentity,
    cwd: Option<PathBuf>,
    skills: HashMap<String, SkillDoc>,
    /// The skills with projects of their own that it opened ([`SkillDoc::identity`]).
    opened: BTreeSet<String>,
    /// Its copies of skills, for the file with the whole lists.
    held: RefCell<Vec<format::HeldSkill>>,
}

impl Scene {
    fn new(profile: &Path, id: &str, is_agy: bool, cwd: Option<&str>) -> Self {
        let threads = audit::read_threads(profile).unwrap_or_default();
        let identity = role::resolve(profile, &threads, id);
        let cwd = cwd.or(identity.folder.as_deref()).map(PathBuf::from);
        let skills = skills::load_all(&SkillRoots::discover(is_agy, cwd.as_deref()));
        Self {
            profile: profile.to_path_buf(),
            id: id.to_owned(),
            is_agy,
            identity,
            cwd,
            skills,
            opened: store::read(profile, id).unwrap_or_default().project_skills,
            held: RefCell::default(),
        }
    }

    fn hold(&self, sure: &Compared, unsure: &[(String, AttachedStatus)]) {
        let all = sure.iter().map(|s| (s, true)).chain(unsure.iter().map(|s| (s, false)));
        *self.held.borrow_mut() = all
            .map(|((name, status), sure)| (name.clone(), *status, sure))
            .collect();
    }

    /// Remembers the project skills the thread has copies of, which it opened itself.
    fn note_opened(&mut self, snapshot: &ClaudeSnapshot) {
        let copies = snapshot.expected_after_compaction();
        let docs = copies.iter().filter_map(|copy| skills::source_doc(copy, &self.skills));
        let opened: Vec<String> = docs
            .filter(|doc| doc.is_for_projects())
            .map(SkillDoc::identity)
            .filter(|identity| !self.opened.contains(identity))
            .collect();
        if !opened.is_empty() {
            self.opened.extend(opened.iter().cloned());
            let _ = store::update(&self.profile, &self.id, |log| log.project_skills.extend(opened));
        }
    }

    /// The management skills of its role, a project's own only where the thread works on that project: in its folder, or
    /// with the skill opened.
    fn management(&self) -> Vec<&SkillDoc> {
        self.role_skills().0
    }

    /// The management skills of its role, and those of them for projects the thread is not seen to work on.
    fn role_skills(&self) -> (Vec<&SkillDoc>, Vec<&SkillDoc>) {
        skills::management_skills_for_role(&self.skills, self.identity.role)
            .into_iter()
            .partition(|skill| skill.applies_in(self.cwd.as_deref()) || self.opened.contains(&skill.identity()))
    }

    /// The skills it is only told to read before the work they cover.
    fn read_first(&self) -> Vec<(String, PathBuf)> {
        let elsewhere = self.role_skills().1.into_iter();
        let mut out: Vec<(String, PathBuf)> = skills::unlabelled_must_invoke(&self.skills)
            .into_iter()
            .map(|(name, path)| (format!("{name} (unlabelled)"), path))
            .collect();
        out.extend(elsewhere.map(|skill| (skill.name.clone(), skill.path.clone())));
        out.sort_by_key(|(name, _)| name.to_ascii_lowercase());
        out
    }

    /// Each copy under its skill's name, compared with the skill's file.
    fn compare(&self, copies: &[SkillCopy]) -> Compared {
        copies
            .iter()
            .map(|copy| {
                let doc = skills::find_doc(copy, &self.skills);
                let name = doc.map_or(&copy.name, |d| &d.name).clone();
                (name, skills::compare_attached(&copy.content, doc))
            })
            .collect()
    }

    fn list_file(&self) -> String {
        let path = store::skill_list_path(&self.profile, &self.id);
        path.to_string_lossy().replace('\\', "/")
    }

    /// Writes the whole lists when one of `texts` had no room for them and names their file.
    fn write_list_named_in<'a>(&self, texts: impl IntoIterator<Item = &'a String>) {
        let file = self.list_file();
        if !texts.into_iter().any(|t| t.contains(&file)) {
            return;
        }
        let list = format::render_skill_list(
            self.identity.role,
            &self.management(),
            &self.read_first(),
            &self.held.borrow(),
        );
        let _ = std::fs::create_dir_all(store::dir(&self.profile));
        let _ = store::replace(Path::new(&file), list.as_bytes());
    }

    fn facts(
        &self,
        log: &store::ThreadLog,
        snapshot: Option<&ClaudeSnapshot>,
        at_compaction: bool,
        hours: u64,
        now_ms: i64,
        local_offset: &dyn Fn(i64) -> i32,
    ) -> String {
        let (attached, open) = match snapshot {
            Some(s) if at_compaction => s.attached_and_open(),
            Some(s) => (s.skills.clone(), Vec::new()),
            None => Default::default(),
        };
        let (attached, open) = (self.compare(&attached), self.compare(&open));
        self.hold(&attached, &open);
        let (count, last_five) = store::window_stats(&log.compactions, now_ms, hours);
        let note = format::render_facts(&FactsInput {
            identity: &self.identity,
            is_agy: self.is_agy,
            hours,
            compaction_count: count,
            last_five_ms: &last_five,
            now_ms,
            // Nothing was read or recorded: counted from now.
            counted_since_ms: (!log.seeded).then(|| log.counting_since_ms.unwrap_or(now_ms)),
            period_start: snapshot.and_then(|s| s.period_start.as_ref()),
            at_compaction,
            skills: &attached,
            unconfirmed: &open,
            read_first: &self.read_first(),
            list_file: &self.list_file(),
            local_offset,
        });
        debug_assert!(note.chars().count() <= FACTS_NOTE_LIMIT);
        self.write_list_named_in([&note]);
        note
    }

    /// The texts of the hooks that give a Claude or ChatGPT thread its role's management skills, one skill each. The last one
    /// lists files instead when there are more skills than hooks, or copies the client is still to attach.
    fn claude_skill_hooks(&self, source: &str, snapshot: &ClaudeSnapshot) -> Vec<String> {
        let (held, expected) = if source == "compact" {
            (Vec::new(), self.compare(&snapshot.expected_after_compaction()))
        } else {
            (self.compare(&snapshot.skills), Vec::new())
        };
        let mut needed = self.management();
        needed.retain(|s| !has_current(&held, s) && !(source == "resume" && was_delivered(snapshot, s)));
        let (checks, mut needed): (Vec<_>, Vec<_>) = needed.into_iter().partition(|s| has_current(&expected, s));
        let whole = if checks.is_empty() && needed.len() <= SKILL_HOOK_SLOTS {
            needed.len()
        } else {
            needed.len().min(SKILL_HOOK_SLOTS - 1)
        };
        let files = needed.split_off(whole);
        let mut hooks: Vec<String> = needed.into_iter().map(format::render_claude_management_skill).collect();
        let list_file = self.list_file();
        let mut lists = Vec::new();
        if !files.is_empty() {
            lists.push(format::render_management_skill_pointers(&files, LIST_LIMIT, &list_file));
        }
        if !checks.is_empty() {
            lists.push(format::render_management_skill_checks(&checks, LIST_LIMIT, &list_file));
        }
        if !lists.is_empty() {
            hooks.push(lists.join("\n"));
        }
        self.write_list_named_in(&hooks);
        hooks
    }

    /// agy's limit for a message is not documented: the files to read in full.
    fn agy_management_notes(&self) -> Vec<String> {
        let skills = self.management();
        if skills.is_empty() {
            return Vec::new();
        }
        let note = format::render_management_skill_pointers(&skills, POINTERS_LIMIT, &self.list_file());
        self.write_list_named_in([&note]);
        vec![note]
    }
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
        "description": "Return this thread's role, recent compactions, start size after compaction and attached skills for the last hours (default 24); a manager's own commits. Pass name to inspect a thread listed under you (a manager may inspect any thread below it).",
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
            let seed = read_seed(path, is_agy, SEED_READ_LIMIT, now_ms);
            if let Ok(updated) = store::apply_seed(profile, &target_id, &seed, now_ms) {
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
    let mut scene = Scene::new(profile, &target_id, is_agy, None);
    if let Some(snapshot) = &snapshot {
        scene.note_opened(snapshot);
    }
    let mut text = scene.facts(&log, snapshot.as_ref(), false, hours, now_ms, local_offset);
    if identity.role == Role::Manager {
        text.push('\n');
        text.push_str(&crate::commits::line(profile, &target_id, now_ms / 1_000));
    }
    Ok(text)
}
