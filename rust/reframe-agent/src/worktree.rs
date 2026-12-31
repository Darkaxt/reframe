//! EnterWorktree and ExitWorktree for the main session. Adapted from OpenClaude
//! src/tools/{EnterWorktreeTool,ExitWorktreeTool} and src/utils/worktree.ts
//! (https://github.com/Twigpine/openclaude @ 2fb88b8).
//!
//! Order matters: approve, revalidate, save the intent, change the disk, save
//! the outcome. Whatever cannot be verified is preserved and reported.
use crate::{history::History, Session, Ui};
use serde_json::{json, Value};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use uuid::Uuid;

mod directory;
mod enter;
// Windows file identity and the repository lock need it; the rest of the crate denies it.
#[allow(unsafe_code)]
mod git;
mod hooks;
mod leave;
mod retained;
mod scoped;
mod state;
mod summary;
#[cfg(test)]
mod tests;

use git::{file_identity, FileIdentity};
use state::{describe_operation, presence, Presence, Snapshot, MAX_RETAINED};
pub(crate) use state::{Handover, Lease, Role, State};

const RECOVER: &str =
    "Use ExitWorktree with action \"keep\" to acknowledge this; it deletes nothing. Work continues in the original directory.";
const NO_SESSION: &str = "No-op: there is no active EnterWorktree session to exit. This tool only operates on worktrees created by EnterWorktree in the current session; it will not touch worktrees created manually or in another session. No filesystem changes were made.";

/// Verbatim paths break many tools. Shorten only to a spelling of the same object.
fn plain(path: &Path) -> PathBuf {
    path.to_str()
        .and_then(|s| s.strip_prefix(r"\\?\"))
        .filter(|s| s.as_bytes().get(1) == Some(&b':') && s.encode_utf16().count() < 259)
        .map(PathBuf::from)
        .filter(|short| {
            short
                .canonicalize()
                .is_ok_and(|c| path.canonicalize().is_ok_and(|p| p == c))
        })
        .unwrap_or_else(|| path.to_owned())
}

fn text<'a>(record: &'a Value, key: &str) -> &'a str {
    record[key].as_str().unwrap_or_default()
}

/// Git removal still uses `branch` from the saved owner record. Displays use
/// the separately observed HEAD, including an explicit null for detached HEAD.
fn visible_branch(record: &Value) -> &Value {
    record.get("observed_branch").unwrap_or(&record["branch"])
}

/// A passive current-checkout label, never a cached or originally owned branch.
pub(crate) fn observed_branch_label(status: &Value) -> Option<&str> {
    match status["branchState"].as_str()? {
        "attached" => Some(status["branch"].as_str().unwrap_or("unknown")),
        "detached" => Some("detached HEAD"),
        _ => Some("unknown"),
    }
}

#[cfg(test)]
pub(crate) struct TestStore(Option<PathBuf>, std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(test)]
impl Drop for TestStore {
    fn drop(&mut self) {
        retained::TEST_STORE.with(|store| *store.borrow_mut() = self.0.take());
    }
}

#[cfg(test)]
pub(crate) fn set_test_store(folder: PathBuf) -> TestStore {
    TestStore(
        retained::TEST_STORE.with(|store| store.replace(Some(folder))),
        std::marker::PhantomData,
    )
}

fn location(record: &Value) -> String {
    match visible_branch(record).as_str() {
        Some(branch) => format!("{} on branch {branch}", text(record, "effective_root")),
        None => text(record, "effective_root").to_owned(),
    }
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `record` stays visible in history after the active state is cleared.
fn receipt(action: &str, outcome: &str, message: &str, record: &Value) -> Value {
    json!({"action":action,"outcome":outcome,"message":message,"worktree":fields(record)})
}

/// What clients and reports may show about a worktree. No identities or rights.
fn fields(record: &Value) -> Value {
    if !record.is_object() {
        return Value::Null;
    }
    json!({
        "name": record["slug"],
        "path": record["effective_root"],
        "branch": visible_branch(record),
        "backend": record["backend"],
        "role": record["role"],
        "originalCwd": record["original_cwd"],
        "originalBranch": record["original_branch"],
        "originalHead": record["original_head"],
        "baselineCommit": record["original_head_commit"],
    })
}

/// Local report view of one historical `agentWorktree` value. Reads nothing
/// else and proves nothing about the present. Callers redact it.
pub(crate) fn project_row(row: &Value) -> Option<Value> {
    if row["version"] != state::VERSION {
        return None;
    }
    let pending = row["operation"].is_object();
    let (state, mut view) = if row["active"].is_object() {
        (if pending { "interrupted" } else { "active" }, fields(&row["active"]))
    } else if pending {
        let operation = &row["operation"];
        (
            "interrupted",
            json!({"name":operation["slug"],"path":operation["worktree_path"],"branch":operation["branch"],"backend":operation["backend"]}),
        )
    } else if row["receipt"]["worktree"].is_object() {
        ("cleared", row["receipt"]["worktree"].clone())
    } else {
        return None;
    };
    view["state"] = json!(state);
    view["outcome"] = row["receipt"]["outcome"].clone();
    Some(view)
}

/// One line of Git output. None when Git answers that there is no such value.
fn git_line(root: &Path, args: &[&str], cancel: &AtomicBool) -> Result<Option<String>, String> {
    let out = crate::process::worktree::run_git(root, args, true, Duration::from_secs(30), cancel, 64 * 1024)?;
    let line = out.stdout_lossy().trim().to_owned();
    match (out.code, line.is_empty()) {
        (0, false) => Ok(Some(line)),
        (0 | 1, true) => Ok(None),
        _ => Err(format!("Git query failed: {}", out.stderr_lossy().trim())),
    }
}
/// None when HEAD is detached.
fn current_branch(root: &Path, cancel: &AtomicBool) -> Result<Option<String>, String> {
    git_line(root, &["symbolic-ref", "--quiet", "--no-recurse", "HEAD"], cancel)?
        .map(|symbol| {
            symbol
                .strip_prefix("refs/heads/")
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "HEAD does not point to a local branch".into())
        })
        .transpose()
}

/// Prove that a saved record still names the very objects it was written for.
fn verify(record: &Value, conversation: &str, cancel: &AtomicBool) -> Result<FileIdentity, String> {
    if record["conversation_id"] != conversation {
        return Err("Worktree belongs to a different conversation".into());
    }
    if record["backend"] == "git" {
        let check = git::validate_resume(record, conversation, cancel)?;
        return check.worktree_identity.filter(|_| check.valid).ok_or_else(|| {
            check
                .reason
                .unwrap_or_else(|| "Worktree identity cannot be verified".into())
        });
    }
    match presence(record) {
        Presence::Same => file_identity(Path::new(text(record, "worktree_path"))),
        Presence::Missing => Err("Worktree directory no longer exists".into()),
        Presence::Replaced => Err("Worktree directory was replaced or redirected".into()),
        Presence::Unknown => Err("Worktree identity cannot be verified".into()),
    }
}

/// Passive status must not start Git. Read only the bounded metadata files of
/// the verified checkout and its recorded admin directory, never a new Git root.
fn read_git_marker(path: &Path) -> Result<String, String> {
    const LIMIT: u64 = 64 * 1024;
    if git::is_reparse_point(path)? || !path.is_file() {
        return Err("Git metadata is not a regular file".into());
    }
    let mut value = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(LIMIT + 1).read_to_string(&mut value))
        .map_err(|e| e.to_string())?;
    if value.len() as u64 > LIMIT {
        return Err("Git metadata is too large".into());
    }
    Ok(value.trim_end_matches(['\r', '\n']).to_owned())
}

/// The entered checkout, verified now and under this conversation's lease. None when there is
/// none to be in; an error while the state needs attention first.
pub(crate) fn checked_checkout(session: &Session) -> Result<Option<PathBuf>, String> {
    let state = &session.history.worktree;
    let saved = state.saved();
    if state.unreadable() {
        return Err("Worktree state was written by another version".into());
    }
    if let Some(reason) = state.recovery().or_else(|| describe_operation(saved)) {
        return Err(reason);
    }
    let record = &saved.active;
    if record.is_null() {
        return Ok(None);
    }
    let role = Role::of(record)?;
    let id = verify(record, state.conversation(), &session.cancel)?;
    if !state
        .lease()
        .is_some_and(|lease| lease.held_for(state.conversation(), role) && lease.covers(&id))
    {
        return Err("This session does not hold the worktree".into());
    }
    let root = PathBuf::from(text(record, "effective_root"));
    if !file_identity(&root)?.same_object(&id) {
        return Err("Worktree directory was replaced or redirected".into());
    }
    Ok(Some(root))
}

/// Effective root for a reopened session. Never changes the disk or the
/// transcript. Anything unverified opens in the original directory, with the
/// reason in `worktree_status` and `worktree_guidance`.
pub(crate) fn restore_root(history: &History, root: &Path, cancel: &AtomicBool) -> Result<PathBuf, String> {
    switch_root(history, root, None, cancel).map(|(root, _)| root)
}

/// `restore_root` for a switch between open conversations. Resolve the target
/// before releasing the previous session. When both use one checkout, its lease
/// is lent until the handover is committed, or returned when that is dropped.
pub(crate) fn switch_root(
    history: &History,
    root: &Path,
    previous: Option<&Arc<Lease>>,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Option<Handover>), String> {
    let state = &history.worktree;
    state.set_lease(None);
    state.set_recovery(None);
    state.set_notice(None);
    state.set_manual(None);
    if root != history.launch_root() {
        return Err("Session launch directory mismatch".into());
    }
    let saved = state.saved();
    let problem = if state.unreadable() {
        "Worktree state was written by another version. It is preserved and unavailable here. Work continues in the original directory.".into()
    } else if let Some(path) = state.foreign() {
        format!("This is a copy of a conversation that used a worktree at {path}. The copy does not own it and works in the original directory.")
    } else if let Some(pending) = describe_operation(saved) {
        format!("{pending} {RECOVER}")
    } else if saved.active.is_null() {
        return Ok((directory::resume(state, root.to_owned()), None));
    } else {
        let conversation = state.conversation();
        let checked = Role::of(&saved.active).and_then(|role| {
            let id = verify(&saved.active, conversation, cancel)?;
            Ok(
                match previous.filter(|p| p.covers(&id) && !p.held_for(conversation, role)) {
                    Some(shared) => (shared.clone(), Some(shared.lend(conversation, role))),
                    None => (Lease::acquire(&id, conversation, role)?, None),
                },
            )
        });
        if cancel.load(Ordering::Acquire) {
            return Err("Cancelled".into());
        }
        match checked {
            Ok((lease, handover)) => {
                state.set_lease(Some(lease));
                // Settings are not loaded yet; the choice made at creation is saved.
                state.set_manual(scoped::manual(&saved.active, &Value::Null, cancel));
                let base = PathBuf::from(text(&saved.active, "effective_root"));
                return Ok((directory::resume(state, base), handover));
            }
            Err(e) => format!(
                "Cannot return to the worktree {}: {e}. {RECOVER}",
                location(&saved.active)
            ),
        }
    };
    state.set_recovery(Some(problem));
    Ok((root.to_owned(), None))
}

fn save(history: &mut History, provider: &str, next: Snapshot) -> Result<(), String> {
    let row = history.worktree.encode(&next)?;
    history.append(provider, row, "agent_worktree")?;
    history.worktree.commit(next);
    Ok(())
}

/// In-place `/branch` only: the forked history goes on in the same directory and,
/// as a consumer, in the same checkout. An independent fork or import must not
/// call this. The source is unchanged; follow with `switch_root` on the target.
pub(crate) fn bind_branch(source: &Session, target: &mut History) -> Result<(), String> {
    let from = &source.history.worktree;
    let saved = from.saved();
    let moved = !saved.directory.is_null();
    let entered = !saved.active.is_null();
    if !saved.operation.is_null() || entered && from.lease().is_none() || !entered && !moved {
        return Ok(());
    }
    if target.id == source.history.id || target.launch_root() != source.history.launch_root() {
        return Err("Branch must be a new conversation in the same workspace".into());
    }
    let own = target.worktree.saved();
    if !own.active.is_null() || !own.operation.is_null() {
        return Err("Branch already has its own worktree state".into());
    }
    let mut next = own.clone();
    next.directory = saved.directory.clone();
    if entered {
        next.active = saved.active.clone();
        next.active["conversation_id"] = json!(target.worktree.conversation());
        next.active["role"] = json!("consumer");
    }
    save(target, &source.provider.name, next)
}

fn enter_name(input: &Value) -> Result<Option<&str>, String> {
    let fields = input.as_object().ok_or("Expected EnterWorktree arguments")?;
    if let Some(key) = fields.keys().find(|k| *k != "name") {
        return Err(format!("Unknown EnterWorktree field: {key}"));
    }
    match fields.get("name") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => Ok(Some(name)),
        Some(_) => Err("Worktree name must be text".into()),
    }
}

fn exit_action(input: &Value) -> Result<(bool, bool), String> {
    let fields = input.as_object().ok_or("Expected ExitWorktree arguments")?;
    if let Some(key) = fields.keys().find(|k| *k != "action" && *k != "discard_changes") {
        return Err(format!("Unknown ExitWorktree field: {key}"));
    }
    let remove = match fields.get("action").and_then(Value::as_str) {
        Some("keep") => false,
        Some("remove") => true,
        _ => return Err("ExitWorktree action must be \"keep\" or \"remove\"".into()),
    };
    match fields.get("discard_changes") {
        None | Some(Value::Null) => Ok((remove, false)),
        Some(Value::Bool(discard)) => Ok((remove, *discard)),
        Some(_) => Err("discard_changes must be true or false".into()),
    }
}

fn generated_name() -> String {
    const FIRST: [&str; 16] = [
        "amber", "brisk", "calm", "clear", "cosy", "deep", "eager", "fresh", "gentle", "keen", "lucid", "mellow",
        "quiet", "steady", "swift", "warm",
    ];
    const SECOND: [&str; 16] = [
        "birch", "brook", "cedar", "cloud", "cove", "dune", "fern", "grove", "harbor", "lake", "maple", "meadow",
        "pine", "reef", "ridge", "river",
    ];
    let id = Uuid::new_v4();
    let bytes = id.as_bytes();
    format!(
        "{}-{}-{:02x}{:02x}{:02x}",
        FIRST[usize::from(bytes[0] % 16)],
        SECOND[usize::from(bytes[1] % 16)],
        bytes[2],
        bytes[3],
        bytes[4]
    )
}

impl Session {
    pub(crate) fn worktree_call(&mut self, name: &str, input: &Value, ui: &mut dyn Ui) -> Result<String, String> {
        self.active()?;
        if !ui.interactive() || !ui.interviews_allowed() {
            return Err("Worktree changes require an interactive main session".into());
        }
        if self.history.plan.active {
            return Err("Plan mode forbids this operation".into());
        }
        if self.history.worktree.unreadable() {
            return Err("Worktree state was written by another version; nothing changed".into());
        }
        let result = match name {
            "EnterWorktree" => self.enter_worktree(enter_name(input)?, ui)?,
            "ExitWorktree" => {
                let (remove, discard) = exit_action(input)?;
                self.exit_worktree(remove, discard, ui)?
            }
            _ => return Err("Unknown tool".into()),
        };
        Ok(result.to_string())
    }

    /// Hold a clone between host turns so the checkout stays reserved.
    pub(crate) fn worktree_lease(&self) -> Option<Arc<Lease>> {
        self.history.worktree.lease()
    }

    pub(crate) fn worktree_status(&self) -> Value {
        let state = &self.history.worktree;
        let saved = state.saved();
        let recovery = state.recovery();
        let retained: Vec<_> = saved
            .retained
            .iter()
            .map(|r| json!({"name":r["slug"],"path":r["effective_root"],"branch":visible_branch(r)}))
            .collect();
        let mut status = fields(&saved.active);
        status["state"] = json!(if recovery.is_some() {
            "recovery"
        } else if saved.active.is_null() {
            "none"
        } else {
            "active"
        });
        if saved.active.is_null() {
            status["originalCwd"] = json!(self.history.launch_root());
        } else if saved.active["backend"] == "git" {
            let observed = self.status_branch();
            status["branchState"] = json!(match &observed {
                Ok(Some(_)) => "attached",
                Ok(None) => "detached",
                Err(_) => "unknown",
            });
            status["branch"] = json!(observed.ok().flatten());
        }
        status["cwd"] = json!(self.root);
        status["notice"] = json!(state.notice());
        status["manualGit"] = json!(state.manual());
        status["canRemove"] = json!(
            recovery.is_none()
                && self.owns_worktree(&saved.active)
                && (saved.active["backend"] == "git" || hooks::may_remove(&saved.active))
        );
        status["recovery"] = json!(recovery);
        status["retained"] = json!(retained);
        status
    }

    fn status_branch(&self) -> Result<Option<String>, String> {
        let state = &self.history.worktree;
        let record = &state.saved().active;
        if state.recovery().is_some() || !state.saved().operation.is_null() {
            return Err("The checkout is in recovery".into());
        }
        let role = Role::of(record)?;
        let lease = state.lease().filter(|l| l.held_for(state.conversation(), role));
        let Some(lease) = lease else {
            return Err("This session does not hold the worktree".into());
        };
        let checkout = file_identity(Path::new(text(record, "worktree_path")))?;
        let recorded = FileIdentity::from_value(&record["worktree_identity"])?;
        if checkout.is_reparse_point || !checkout.same_object(&recorded) || !lease.covers(&checkout) {
            return Err("The checkout is no longer verified".into());
        }
        let marker = read_git_marker(&checkout.canonical_path.join(".git"))?;
        let git_dir = marker
            .strip_prefix("gitdir: ")
            .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']))
            .ok_or("Invalid linked worktree Git directory")?;
        let admin = file_identity(&checkout.canonical_path.join(git_dir))?;
        if admin.is_reparse_point || !admin.same_object(&FileIdentity::from_value(&record["git_identity"])?) {
            return Err("Worktree Git directory changed".into());
        }
        let head = read_git_marker(&admin.canonical_path.join("HEAD"))?;
        if let Some(branch) = head.strip_prefix("ref: refs/heads/").filter(|s| {
            !s.is_empty()
                && !s
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || crate::unsafe_plan_char(c))
        }) {
            Ok(Some(branch.to_owned()))
        } else if matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()) {
            Ok(None)
        } else {
            Err("Unrecognized worktree HEAD".into())
        }
    }

    /// For the system prompt. Empty outside a worktree.
    pub(crate) fn worktree_guidance(&self) -> String {
        let state = &self.history.worktree;
        if let Some(reason) = state.recovery() {
            return format!("Worktree recovery: {reason}");
        }
        let active = &state.saved().active;
        let notice = state.notice().unwrap_or_default();
        if active.is_null() {
            return notice;
        }
        let place = if self.root == Path::new(text(active, "effective_root")) {
            String::new()
        } else {
            format!(" The current directory is {}.", self.root.display())
        };
        let shared = if Role::of(active) == Ok(Role::Owner) {
            ""
        } else {
            " Another conversation made it, so ExitWorktree can keep but not remove it."
        };
        format!(
            "This session works in the worktree {}. Do not edit the original directory {}. Leave only through ExitWorktree, when the user asks.{shared}{place} {notice}",
            text(active, "effective_root"),
            self.history.launch_root().display()
        )
        .trim_end()
        .to_owned()
    }

    /// The saved role and the live lease must agree. A receipt never counts.
    fn owns_worktree(&self, record: &Value) -> bool {
        let state = &self.history.worktree;
        Role::of(record) == Ok(Role::Owner)
            && state
                .lease()
                .is_some_and(|lease| lease.held_for(state.conversation(), Role::Owner))
    }

    fn save_worktree(&mut self, next: Snapshot) -> Result<(), String> {
        save(&mut self.history, &self.provider.name, next)
    }
    /// Save what already happened on disk. A failed save must not hide it.
    fn record_outcome(&mut self, next: Snapshot, message: &str) -> Result<(), String> {
        self.save_worktree(next).map_err(|e| {
            format!("{message} This outcome could not be saved: {e}. Reopen the session; do not repeat it.")
        })
    }
}
