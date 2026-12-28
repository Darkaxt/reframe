//! Thread role resolution and parent-child authorization using Reframe's `threads.json` and `audit.rs`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::audit::{self, field};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Manager,
    Service,
    Reviewer,
    Worker,
    Auditor,
    /// One run of a scheduled task, in a thread of its own.
    Run,
    /// Not in Reframe's thread list.
    Unknown,
}

impl Role {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Role::Manager => "manager",
            Role::Service => "service thread",
            Role::Reviewer => "reviewer",
            Role::Worker => "worker",
            Role::Auditor => "auditor",
            Role::Run => "run of a scheduled task",
            Role::Unknown => "unknown",
        }
    }

    pub(crate) fn from_label(label: &str) -> Self {
        [
            Role::Manager,
            Role::Service,
            Role::Reviewer,
            Role::Worker,
            Role::Auditor,
            Role::Run,
        ]
        .into_iter()
        .find(|r| r.label() == label)
        .unwrap_or(Role::Unknown)
    }

    /// Matches values used in SKILL.md `metadata.roles`.
    pub(crate) fn matches_metadata_role(self, entry: &str) -> bool {
        let norm = entry.trim().to_ascii_lowercase();
        if norm == "all" || norm == "*" {
            return true;
        }
        match self {
            Role::Manager => norm == "manager",
            Role::Service => norm == "service" || norm == "service thread" || norm == "service-thread",
            Role::Reviewer => norm == "reviewer",
            Role::Worker => norm == "worker",
            Role::Auditor => norm == "auditor",
            Role::Run | Role::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadIdentity {
    pub role: Role,
    /// Name of the thread this thread is listed under; None when at the top level.
    pub parent_name: Option<String>,
    pub provider: String,
    pub conversation_id: Option<String>,
    pub folder: Option<String>,
}

/// Resolves a thread's role and hierarchy from `threads.json` and `audits.jsonl`, reusing `audit::is_manager` and
/// `audit::find_auditor`.
pub(crate) fn resolve(profile: &Path, threads: &[Value], thread_id: &str) -> ThreadIdentity {
    let Some(me) = threads.iter().find(|t| field(t, "id") == thread_id) else {
        return ThreadIdentity {
            role: Role::Unknown,
            parent_name: None,
            provider: String::new(),
            conversation_id: None,
            folder: None,
        };
    };
    let parent_name = parent_id(me).map(|id| {
        threads
            .iter()
            .find(|t| field(t, "id") == id)
            .map(|t| field(t, "name"))
            .filter(|n| !n.is_empty())
            .unwrap_or(id)
            .to_owned()
    });
    let role = if is_auditor(profile, threads, me) {
        Role::Auditor
    } else if audit::is_manager(me) {
        Role::Manager
    } else {
        match field(me, "role").to_ascii_lowercase().as_str() {
            "worker" => Role::Worker,
            "service" => Role::Service,
            "reviewer" => Role::Reviewer,
            "auditor" => Role::Auditor,
            _ if !field(me, "runOf").is_empty() => Role::Run,
            // Under another thread, with no role recorded: one the user asked for or placed there, or one opened before
            // roles were recorded. It keeps its own work and hands its changes to the manager above, as a service does.
            _ => Role::Service,
        }
    };
    let opt = |key: &str| {
        let v = field(me, key).trim();
        (!v.is_empty()).then(|| v.to_owned())
    };
    ThreadIdentity {
        role,
        parent_name,
        provider: field(me, "provider").to_ascii_lowercase(),
        conversation_id: opt("conversationId"),
        folder: opt("folder"),
    }
}

/// The thread it is listed under (its opener, in a list that does not say), None at the top level.
pub(crate) fn parent_id(thread: &Value) -> Option<&str> {
    let id = match thread.get("parent") {
        Some(parent) => parent.as_str().unwrap_or(""),
        None => field(thread, "openedBy"),
    };
    (!id.is_empty()).then_some(id)
}

fn is_auditor(profile: &Path, threads: &[Value], candidate: &Value) -> bool {
    let candidate_id = field(candidate, "id");
    let provider = field(candidate, "provider");
    if candidate_id.is_empty() || provider.is_empty() {
        return false;
    }
    let projects_by_manager = manager_projects(profile);
    for mgr in threads {
        let mgr_id = field(mgr, "id");
        if mgr_id.is_empty() || mgr_id == candidate_id || !audit::is_manager(mgr) {
            continue;
        }
        let mut names: Vec<&str> = Vec::new();
        let mgr_name = field(mgr, "name");
        if !mgr_name.is_empty() {
            names.push(mgr_name);
        }
        if let Some(projects) = projects_by_manager.get(mgr_id) {
            for project in projects {
                names.push(project.as_str());
            }
        }
        if names.is_empty() {
            continue;
        }
        if let Some(found) = audit::find_auditor(threads, provider, &names, mgr_id) {
            if field(found, "id") == candidate_id {
                return true;
            }
        }
    }
    false
}

fn manager_projects(profile: &Path) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(profile.join(audit::LEDGER)) else {
        return map;
    };
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["kind"] != "request" {
            continue;
        }
        let mgr = field(&entry, "manager");
        let project = field(&entry, "project");
        if !mgr.is_empty() && !project.is_empty() {
            let list = map.entry(mgr.to_owned()).or_default();
            if !list.iter().any(|p| p.eq_ignore_ascii_case(project)) {
                list.push(project.to_owned());
            }
        }
    }
    map
}

/// Whether `caller_id` may query facts for `target_id`:
/// - Always allowed for itself.
/// - Allowed for any thread directly listed under `caller_id`.
/// - If `caller_id` is a manager, allowed for any thread anywhere below it in the sidebar hierarchy.
pub(crate) fn can_query(threads: &[Value], caller_id: &str, target_id: &str) -> bool {
    if caller_id == target_id {
        return true;
    }
    let Some(caller) = threads.iter().find(|t| field(t, "id") == caller_id) else {
        return false;
    };
    let caller_is_manager = audit::is_manager(caller);
    let Some(mut cur) = threads.iter().find(|t| field(t, "id") == target_id) else {
        return false;
    };
    let mut seen = HashSet::new();
    while seen.insert(field(cur, "id").to_owned()) {
        let Some(up) = parent_id(cur) else {
            return false;
        };
        if up == caller_id {
            return true;
        }
        if !caller_is_manager {
            return false;
        }
        let Some(parent) = threads.iter().find(|t| field(t, "id") == up) else {
            return false;
        };
        cur = parent;
    }
    false
}

/// Finds a thread by name, preferring one `caller_id` is allowed to query when names collide.
pub(crate) fn find_by_name<'a>(threads: &'a [Value], caller_id: &str, name: &str) -> Result<&'a Value, String> {
    let wanted = name.trim();
    let matches: Vec<&Value> = threads
        .iter()
        .filter(|t| {
            field(t, "name").trim().eq_ignore_ascii_case(wanted)
                || field(t, "id") == wanted
                || field(t, "conversationId") == wanted
        })
        .collect();
    if matches.is_empty() {
        return Err(format!("No thread named \"{wanted}\" was found in Reframe."));
    }
    if let Some(allowed) = matches
        .iter()
        .copied()
        .find(|t| can_query(threads, caller_id, field(t, "id")))
    {
        return Ok(allowed);
    }
    Ok(matches[0])
}
