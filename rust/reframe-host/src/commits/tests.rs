use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::record::{Author, Entry, Lines, Operation};
use super::*;
use serde_json::json;

/// A folder of a test's own, gone with it.
pub(super) struct Folder(pub PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    pub fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("reframe-commits-{}", crate::files::random_hex(8)));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }

    pub fn repository() -> Self {
        let folder = Self::new();
        git(&folder.0, &["init", "-q", "-b", "main"]);
        folder
    }

    pub fn write(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    pub fn commit(&self, message: &str) {
        git(&self.0, &["add", "-A"]);
        git(&self.0, &["commit", "-qm", message]);
    }

    fn text(&self) -> String {
        self.0.to_string_lossy().replace('\\', "/")
    }
}

fn run_git(folder: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid"])
        .args(args)
        .current_dir(folder)
        .output()
        .unwrap()
}

pub(super) fn git(folder: &Path, args: &[&str]) -> String {
    let out = run_git(folder, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

pub(super) fn try_git(folder: &Path, args: &[&str]) -> bool {
    run_git(folder, args).status.success()
}

/// A host's record with the threads of a list: manager `m`, its worker `w` and its service thread `s`.
struct Host {
    profile: Folder,
    commits: Commits,
}

impl Host {
    fn new() -> Self {
        let profile = Folder::new();
        let list = json!({ "threads": [
            { "id": "m", "name": "Manager", "parent": null, "openedBy": null, "provider": "claude", "conversationId": "c-m" },
            { "id": "w", "name": "Worker", "parent": "m", "openedBy": "m", "role": "worker", "provider": "gemini",
              "conversationId": "c-w" },
            { "id": "s", "name": "Service", "parent": "m", "openedBy": "m", "role": "service", "provider": "claude" },
        ] });
        std::fs::write(profile.0.join("threads.json"), list.to_string()).unwrap();
        let commits = Commits::new(profile.0.clone());
        Self { profile, commits }
    }

    fn saw(&self, thread: &str, event: &str, payload: Value) {
        self.commits.saw(thread, event, &payload);
        let (done, wait) = channel();
        let sync = Event {
            thread: String::new(),
            at_ms: 0,
            what: What::Sync(done),
        };
        self.commits.events.send(sync).unwrap();
        wait.recv_timeout(Duration::from_secs(60)).unwrap();
    }

    fn starts(&self, thread: &str, call: &str, command: &str) {
        self.saw(thread, "PreToolUse", call_of(call, command));
    }

    fn ends(&self, thread: &str, call: &str) {
        self.saw(thread, "PostToolUse", call_of(call, ""));
    }

    /// A whole call of the thread that does `work` in the folder it names.
    fn runs(&self, thread: &str, command: &str, work: impl FnOnce()) {
        self.starts(thread, "whole", command);
        work();
        self.ends(thread, "whole");
    }

    fn entries(&self) -> Vec<Entry> {
        record::read(&self.profile.0).unwrap()
    }

    fn last(&self) -> Entry {
        self.entries().pop().unwrap()
    }
}

fn call_of(call: &str, command: &str) -> Value {
    json!({ "tool_name": "Bash", "tool_use_id": call, "tool_input": { "command": command }, "cwd": "C:/" })
}

fn thread_of(entry: &Entry) -> Option<&str> {
    entry.author().map(|a| a.thread.as_str())
}

#[test]
fn a_commit_is_written_down_with_its_thread_although_its_worktree_is_gone() {
    let (host, repo) = (Host::new(), Folder::repository());
    repo.write("a.rs", "1\n");
    repo.commit("base");
    let base = git(&repo.0, &["rev-parse", "HEAD"]);
    let other = Folder::new();
    let tree = other.0.join("tree");
    git(
        &repo.0,
        &["worktree", "add", "-q", "-b", "topic", &tree.to_string_lossy()],
    );
    // Relative to the folder before it, as threads write it.
    let command = format!("cd {} && cd tree && git commit -m 'words nobody keeps'", other.text());
    let mut call = call_of("1", &command);
    call["agent_id"] = json!("inner");
    host.saw("w", "PreToolUse", call);
    std::fs::write(tree.join("hidden-name.rs"), "1\n2\n").unwrap();
    git(&tree, &["add", "-A"]);
    git(&tree, &["commit", "-qm", "words nobody keeps"]);
    let commit = git(&tree, &["rev-parse", "HEAD"]);
    git(&repo.0, &["worktree", "remove", "--force", &tree.to_string_lossy()]);
    host.ends("w", "1");

    let entry = host.last();
    assert_eq!((entry.commit, entry.parents), (commit, vec![base]));
    assert_eq!(entry.operation, Operation::Commit);
    assert_eq!(entry.branch.as_deref(), Some("topic"));
    assert!(entry.checkout.ends_with("/tree") && !entry.repository.ends_with("/tree"));
    assert!(entry.time > 0 && entry.patch.is_some());
    assert_eq!(entry.lines.unwrap().product, Lines(2, 0));
    let author = Author {
        thread: "w".into(),
        name: "Worker".into(),
        role: "worker".into(),
        opener: "m".into(),
        manager: "m".into(),
        provider: "gemini".into(),
        conversation: "c-w".into(),
        inner: true,
    };
    assert_eq!(entry.threads, [author]);
    let kept = std::fs::read_to_string(host.profile.0.join("commits.jsonl")).unwrap();
    assert!(!kept.contains("nobody") && !kept.contains("hidden-name"), "{kept}");
}

#[test]
fn a_commit_two_threads_may_have_made_is_not_known() {
    let (host, repo) = (Host::new(), Folder::repository());
    let here = format!("cd {} && git commit -m x", repo.text());
    // Nobody's command: not Reframe's to tell.
    repo.write("a.rs", "0\n");
    repo.commit("outside");
    host.starts("w", "1", &here);
    host.starts("s", "1", &here);
    repo.write("a.rs", "1\n");
    repo.commit("one");
    repo.write("a.rs", "2\n");
    repo.commit("two");
    host.ends("w", "1");
    host.ends("s", "1");
    let made: Vec<_> = host
        .entries()
        .into_iter()
        .filter(|e| e.lines.unwrap().product.1 > 0)
        .collect();
    assert_eq!(made.len(), 2);
    for entry in &made {
        let threads: Vec<_> = entry.threads.iter().map(|a| a.thread.as_str()).collect();
        assert_eq!((threads, thread_of(entry)), (vec!["w", "s"], None));
    }
    // One that ended before the commit was there did not make it, nor did one elsewhere, also within the same second.
    let elsewhere = Folder::repository();
    host.starts("m", "1", &format!("git -C {} status", elsewhere.text()));
    host.runs("s", &here, || ());
    host.runs("w", &here, || {
        repo.write("a.rs", "3\n");
        repo.commit("three");
    });
    assert_eq!(thread_of(&host.last()), Some("w"));
}

#[test]
fn a_command_that_goes_on_is_followed_to_its_end() {
    let (host, repo) = (Host::new(), Folder::repository());
    let mut call = call_of("1", &format!("cd {}; ./all.sh", repo.text()));
    call["tool_input"]["run_in_background"] = json!(true);
    host.saw("w", "PreToolUse", call.clone());
    call["tool_response"] = json!({ "backgroundTaskId": "task1" });
    host.saw("w", "PostToolUse", call);
    let commit = |text: &str| {
        repo.write("a.rs", text);
        repo.commit(text);
        git(&repo.0, &["rev-parse", "HEAD"])
    };
    let first = commit("1\n");
    // The thread stops, its command goes on.
    host.saw("w", "Stop", json!({ "background_tasks": [{ "id": "task1" }] }));
    assert_eq!(host.last().commit, first);
    let second = commit("2\n");
    host.saw("w", "Stop", json!({ "background_tasks": [] }));
    assert_eq!(host.last().commit, second);
    let made = host.entries();
    assert!(made.len() == 2 && made.iter().all(|e| thread_of(e) == Some("w")));
    // It is over now.
    commit("3\n");
    host.saw("w", "Stop", json!({ "background_tasks": [] }));
    assert_eq!(host.entries().len(), 2);
}

#[test]
fn a_gemini_call_is_over_at_the_next_model_call_unless_it_went_on() {
    let (host, repo) = (Host::new(), Folder::repository());
    let call = |wait: i64| {
        json!({ "tool_name": "Bash", "tool_input": { "command": "git commit" }, "cwd": repo.text(), "reframe_agy": true,
            "wait_ms": wait })
    };
    let model = || host.saw("w", "UserPromptSubmit", json!({ "reframe_agy": true }));
    let commit = |text: &str| {
        repo.write("a.rs", text);
        repo.commit(text);
    };
    host.saw("w", "PreToolUse", call(600_000));
    commit("1\n");
    model();
    assert_eq!(thread_of(&host.last()), Some("w"));
    commit("2\n");
    model();
    assert_eq!(host.entries().len(), 1, "it was over");
    host.saw("w", "PreToolUse", call(0));
    model();
    let before = host.entries().len();
    commit("3\n");
    host.saw("w", "Stop", json!({ "reframe_agy": true, "background": true }));
    commit("4\n");
    host.saw("w", "Stop", json!({ "reframe_agy": true }));
    assert_eq!(host.entries().len(), before + 2, "it went on");
}

#[test]
fn copies_keep_their_source_and_a_squash_is_nobodys_work() {
    let (host, repo) = (Host::new(), Folder::repository());
    let here = format!("cd {} && git x", repo.text());
    repo.write("a.rs", "1\n");
    repo.commit("base");
    // Its second is over: only what comes now is the threads'.
    std::thread::sleep(Duration::from_millis(1_100));
    git(&repo.0, &["switch", "-qc", "topic"]);
    host.runs("w", &here, || {
        repo.write("b.rs", "1\n2\n");
        repo.commit("work");
    });
    let work = host.last();
    git(&repo.0, &["switch", "-q", "main"]);
    host.runs("s", &here, || {
        repo.write("c.rs", "1\n");
        repo.commit("main");
        repo.write("c.rs", "1\n2\n");
        git(&repo.0, &["commit", "-qam", "again", "--amend"]);
    });
    let amend = host.last();
    assert_eq!(amend.operation, Operation::Amend);
    assert_eq!(
        amend.replaces,
        host.entries().iter().rev().nth(1).map(|e| e.commit.clone())
    );
    assert_eq!(amend.lines.unwrap().product, Lines(1, 0));

    // The manager copies, squashes and moves the branch along.
    host.runs("m", &here, || {
        git(&repo.0, &["cherry-pick", "topic"]);
    });
    let copy = host.last();
    assert_eq!((copy.operation, thread_of(&copy)), (Operation::CherryPick, Some("w")));
    assert_eq!(copy.source.as_deref(), Some(work.commit.as_str()));
    git(&repo.0, &["reset", "-q", "--hard", "HEAD~1"]);
    host.runs("s", &here, || {
        repo.write("d.rs", "1\n");
        repo.commit("another base");
    });
    git(&repo.0, &["switch", "-q", "topic"]);
    host.runs("m", &here, || {
        git(&repo.0, &["rebase", "-q", "main"]);
    });
    let rebased = host.last();
    assert_eq!((rebased.operation, thread_of(&rebased)), (Operation::Rebase, Some("w")));
    assert_eq!(rebased.branch.as_deref(), Some("topic"));

    git(&repo.0, &["switch", "-q", "main"]);
    git(&repo.0, &["branch", "-q", "side"]);
    host.runs("m", &here, || {
        git(&repo.0, &["merge", "-q", "--squash", "topic"]);
    });
    host.runs("m", &here, || {
        git(&repo.0, &["commit", "-qm", "squashed"]);
    });
    assert_eq!(host.last().operation, Operation::Squash);
    let count = host.entries().len();
    git(&repo.0, &["switch", "-q", "side"]);
    host.runs("m", &here, || {
        git(&repo.0, &["merge", "-q", "main"]);
    });
    assert_eq!(host.entries().len(), count, "a fast-forward makes no commit");
}
