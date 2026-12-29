use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::record::{Author, Classes, Entry, Lines, Operation};
use super::*;
use crate::running::tests::nothing_told;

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
    commits: Arc<Commits>,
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
        let commits = Arc::new(Commits::new(profile.0.clone(), nothing_told()));
        Self { profile, commits }
    }

    fn saw(&self, thread: &str, event: &str, payload: Value) {
        self.commits.saw(thread, event, &payload);
        self.worked_in();
    }

    /// Waits until all that was seen is worked in.
    fn worked_in(&self) {
        let (done, wait) = channel();
        self.commits.tell("", What::Sync(done));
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
        record::read(&self.profile.0, crate::tasks::now_ms() / 1_000).unwrap()
    }

    fn last(&self) -> Entry {
        self.entries().pop().unwrap()
    }

    fn note(&self, thread: &str, event: &str, payload: &Value) -> Option<String> {
        let given = self.commits.give(thread, event, payload, None)?;
        Some(given["hookSpecificOutput"]["additionalContext"].as_str()?.to_owned())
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
        named: true,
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
fn a_command_that_names_the_operation_counts_before_one_that_waits_there() {
    let (host, repo) = (Host::new(), Folder::repository());
    let here = |rest: &str| format!("cd {} && {rest}", repo.text());
    let mut number = 0;
    let mut made_by = |first: &str, second: &str| {
        host.starts("m", "1", &here(first));
        host.starts("w", "1", &here(second));
        number += 1;
        repo.write("a.rs", &format!("{number}\n"));
        repo.commit("x");
        host.ends("m", "1");
        host.ends("w", "1");
        let threads = host.last().threads.into_iter().map(|a| a.thread);
        threads.collect::<Vec<_>>()
    };
    let wait = "while sleep 9; do git log -1; git status; grep 'git commit' a; done";
    assert_eq!(made_by(wait, "git add -A && git commit -qm x"), ["w"]);
    assert_eq!(made_by("git merge topic", "git commit -m x"), ["m", "w"]);
    assert_eq!(made_by("./wait.sh", "./all.sh"), ["m", "w"]);
    assert_eq!(made_by("git status", "git log"), ["m", "w"]);
    assert!(!host.commits.has_note("m"), "none is known to be the manager's");
}

#[test]
fn an_operation_counts_only_in_the_checkout_it_runs_in() {
    let (host, one, two) = (Host::new(), Folder::repository(), Folder::repository());
    let both = format!(
        "git -C {} commit -m x; cd {} && git log && sleep 9",
        one.text(),
        two.text()
    );
    let made_in = |repo: &Folder| {
        repo.write("a.rs", &crate::files::random_hex(4));
        repo.commit("x");
    };
    host.starts("m", "1", &both);
    host.starts("w", "1", &format!("git -C {} commit -m x", two.text()));
    made_in(&two);
    host.ends("w", "1");
    assert_eq!(thread_of(&host.last()), Some("w"), "the manager only reads there");
    made_in(&one);
    host.ends("m", "1");
    assert_eq!(thread_of(&host.last()), Some("m"));
    // What its text does not tell the place of may be there.
    host.starts(
        "m",
        "2",
        &format!("cat {}/a.rs; cd $ELSEWHERE && git commit -m x", two.text()),
    );
    host.starts("w", "2", &format!("git -C {} commit -m x", two.text()));
    made_in(&two);
    host.ends("w", "2");
    assert_eq!(thread_of(&host.last()), None);
    host.ends("m", "2");
    // A squash in one checkout makes no squash of a commit in the other.
    let squash = format!(
        "git -C {} merge --squash topic; git -C {} commit -m x",
        one.text(),
        two.text()
    );
    host.runs("w", &squash, || made_in(&two));
    assert_eq!(host.last().operation, Operation::Commit);
}

#[test]
fn a_copy_is_of_a_commit_of_its_repository_and_of_nobody_when_two_fit() {
    let host = Host::new();
    let here = |repo: &Folder| format!("cd {} && git x", repo.text());
    let new = || {
        let repo = Folder::repository();
        repo.write("a.rs", "1\n");
        repo.commit("base");
        git(&repo.0, &["branch", "topic"]);
        git(&repo.0, &["tag", "base"]);
        repo.write("d.rs", "1\n");
        repo.commit("main goes on");
        git(&repo.0, &["switch", "-q", "topic"]);
        repo
    };
    let (one, two) = (new(), new());
    std::thread::sleep(Duration::from_millis(1_100));
    let bump = |thread: &str, repo: &Folder| {
        host.runs(thread, &here(repo), || {
            repo.write("b.rs", "2\n");
            repo.commit(&format!("the same change by {thread}"));
        });
        host.last().commit
    };
    let copy = |repo: &Folder, args: &[&str]| {
        host.runs("m", &here(repo), || drop(git(&repo.0, args)));
        host.last()
    };
    let work = bump("w", &one);
    bump("s", &two);
    git(&one.0, &["switch", "-q", "main"]);
    let picked = copy(&one, &["cherry-pick", "topic"]);
    assert_eq!(
        (picked.source.as_deref(), thread_of(&picked)),
        (Some(&*work), Some("w"))
    );

    // Another thread made the same change on another branch: only what git names tells which one it is.
    git(&one.0, &["switch", "-qc", "second", "base"]);
    let second = bump("s", &one);
    git(&one.0, &["switch", "-qc", "third", "base"]);
    one.write("c.rs", "1\n");
    one.commit("another base");
    let either = copy(&one, &["cherry-pick", "topic"]);
    assert_eq!((either.source, either.threads), (None, Vec::new()));
    git(&one.0, &["reset", "-q", "--hard", "HEAD~1"]);
    let named = copy(&one, &["cherry-pick", "-x", "second"]);
    assert_eq!(
        (named.source.as_deref(), thread_of(&named)),
        (Some(&*second), Some("s"))
    );
    git(&one.0, &["reset", "-q", "--hard", "HEAD~1"]);
    git(&one.0, &["switch", "-q", "topic"]);
    let rebased = copy(&one, &["rebase", "-q", "third"]);
    assert_eq!(
        (rebased.source.as_deref(), thread_of(&rebased)),
        (Some(&*work), Some("w"))
    );

    // Another clone that fetched it has it too.
    let other = Folder::new();
    git(&other.0, &["clone", "-q", &two.text(), "."]);
    git(&other.0, &["switch", "-qc", "fourth", "origin/main"]);
    other.write("c.rs", "1\n");
    other.commit("another base");
    let fetched = copy(&other, &["cherry-pick", "origin/topic"]);
    assert_eq!(thread_of(&fetched), Some("s"));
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
    assert!(!host.commits.has_note("m"), "nothing of it is its own work");
}

#[test]
fn a_manager_is_told_once_for_a_piece_of_work() {
    let (host, repo) = (Host::new(), Folder::repository());
    let here = format!("cd {} && git commit -m x", repo.text());
    let commit = |thread: &str, path: &str, text: &str| {
        host.runs(thread, &here, || {
            repo.write(path, text);
            repo.commit("x");
        });
    };
    commit("m", "notes.md", "1\n");
    commit("w", "a.rs", "1\n");
    commit("s", "b.rs", "1\n");
    for thread in ["m", "w", "s"] {
        assert!(!host.commits.has_note(thread), "{thread}");
    }
    commit("m", "src/c.rs", "1\n2\n");
    let shell = call_of("1", "ls");
    let mut inner = shell.clone();
    inner["agent_id"] = json!("inner");
    assert_eq!(host.note("m", "PostToolUse", &inner), None, "an inner agent's hook");
    assert_eq!(host.note("m", "Stop", &json!({ "stop_hook_active": true })), None);
    assert_eq!(host.note("m", "Notification", &json!({})), None);
    let note = host.note("m", "PreToolUse", &shell).unwrap();
    let commit_id = host.last().commit;
    for part in [
        &commit_id[..10],
        "main",
        "2 changed lines of code and 0 of tests",
        "src/c.rs",
        "is this merging",
        "hand the rest over",
        "`Own work:",
        "there is nothing to do",
    ] {
        assert!(note.contains(part), "{part}: {note}");
    }
    assert!(!note.contains("conflict"), "that limit is not told: {note}");
    commit("m", "src/c.rs", "1\n");
    assert!(!host.commits.has_note("m"), "the same piece of work");
    git(&repo.0, &["switch", "-qc", "topic"]);
    commit("m", "tests/c.rs", "1\n");
    assert!(host.note("m", "Stop", &json!({})).unwrap().contains("topic"));
}

fn own(time: i64, operation: Operation, lines: u64) -> Entry {
    Entry {
        time,
        operation,
        commit: "a".repeat(40),
        threads: vec![Author {
            thread: "m".into(),
            role: "manager".into(),
            ..Default::default()
        }],
        lines: Some(Classes {
            product: Lines(lines, 0),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_piece_of_work_ends_after_a_quiet_day() {
    let told = |before: &[Entry], entry: &Entry| note::due(before, entry, &[]).is_some();
    let day = 86_400;
    let chain = [own(0, Operation::Commit, 1), own(day, Operation::Commit, 1)];
    assert!(told(&[], &chain[0]));
    assert!(!told(&chain, &own(2 * day - 1, Operation::Amend, 1)));
    assert!(told(&chain, &own(2 * day + 1, Operation::Commit, 1)));
    // Merges of a manager's own trade neither tell nor count.
    let merge = [own(0, Operation::Merge, 20)];
    assert!(!told(&[], &merge[0]));
    assert!(told(&merge, &own(1, Operation::Merge, 21)));
    for copy in [Operation::CherryPick, Operation::Rebase, Operation::Squash] {
        assert!(!told(&[], &own(0, copy, 100)));
    }
    let mut unknown = own(0, Operation::Commit, 9);
    unknown.threads.push(Author::default());
    assert!(!told(&[], &unknown));
}

#[test]
fn a_note_joins_what_the_hook_says_already() {
    let host = Host::new();
    let add = || host.commits.notes.add("m".into(), "note".into(), 0);
    let give =
        |event: &str, payload: Value, answer: Value| host.commits.give("m", event, &payload, Some(answer)).unwrap();
    add();
    let refused = json!({ "hookSpecificOutput": { "permissionDecision": "deny" } });
    assert_eq!(give("PreToolUse", json!({}), refused.clone()), refused);
    let said = json!({ "hookSpecificOutput": { "additionalContext": "quota" } });
    let given = give("UserPromptSubmit", json!({}), said.clone());
    assert_eq!(given["hookSpecificOutput"]["additionalContext"], "quota\nnote");
    add();
    let full =
        json!({ "hookSpecificOutput": { "additionalContext": "x".repeat(crate::thread_facts::HOOK_TEXT_LIMIT) } });
    assert_eq!(give("UserPromptSubmit", json!({}), full.clone()), full);
    assert!(host.commits.has_note("m"), "kept for the next hook");
    let agy = give("UserPromptSubmit", json!({ "reframe_agy": true }), said);
    assert_eq!(
        agy["hookSpecificOutput"]["additionalContexts"],
        json!(["quota", "note"])
    );
    assert!(!host.commits.has_note("m"));
}

/// A hook of the manager's client, and its answer.
async fn post(port: u16, event: &str, body: Value) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "POST /hook/m/{event} HTTP/1.1\r\nX-Reframe-Token: tok\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn a_note_ready_after_the_last_stop_comes_with_the_next_prompt_also_of_another_host() {
    for other_host in [false, true] {
        let (host, repo) = (Host::new(), Folder::repository());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let attached = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let hooks = |commits: Arc<Commits>| {
            let (tx, attached, profile) = (tx.clone(), Arc::clone(&attached), host.profile.0.clone());
            crate::hooks::start_with("tok".into(), tx, attached, None, profile, commits)
        };
        let mut port = hooks(Arc::clone(&host.commits)).await.unwrap();
        let call = call_of("1", &format!("cd {} && git commit -m x", repo.text()));
        post(port, "PreToolUse", call.clone()).await;
        assert_eq!(rx.recv().await.unwrap().event, "PreToolUse");
        repo.write("a.rs", "1\n");
        repo.commit("x");
        // Its measurement goes on until after the turn's only Stop.
        let (go_on, held) = channel();
        host.commits.tell("", What::Hold(held));
        assert!(post(port, "PostToolUse", call).await.ends_with("{}"));
        assert!(post(port, "Stop", json!({})).await.ends_with("{}"));
        assert_eq!(rx.recv().await.unwrap().event, "Stop", "an ordinary stop");
        drop(go_on);
        host.worked_in();
        if other_host {
            port = hooks(Arc::new(Commits::new(host.profile.0.clone(), nothing_told())))
                .await
                .unwrap();
            post(port, "SessionStart", json!({ "source": "resume" })).await;
        }
        let answer = post(port, "UserPromptSubmit", json!({ "prompt": "x" })).await;
        assert!(answer.contains("Own work"), "{answer}");
        let again = post(port, "UserPromptSubmit", json!({ "prompt": "x" })).await;
        assert!(!again.contains("Own work"), "{again}");
        if !other_host {
            // Nor from the file.
            host.worked_in();
            host.saw("m", "SessionStart", json!({ "source": "resume" }));
            assert!(!host.commits.has_note("m"));
        }
    }
}

#[tokio::test]
async fn the_hooks_carry_the_note_within_the_turn() {
    let (host, repo) = (Host::new(), Folder::repository());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let attached = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let port = crate::hooks::start("tok".into(), tx, attached, None, host.profile.0.clone(), nothing_told())
        .await
        .unwrap();
    let post = |event: &'static str, body: Value| post(port, event, body);
    let call = call_of("1", &format!("cd {} && git commit -m x", repo.text()));
    let commit = || {
        repo.write("a.rs", &crate::files::random_hex(4));
        repo.commit("x");
    };
    assert!(post("PreToolUse", call.clone()).await.ends_with("{}"));
    let told = rx.recv().await.unwrap();
    assert_eq!(
        told.payload,
        json!({ "session_id": null }),
        "that it works, not the call"
    );
    commit();
    post("PostToolUse", call.clone()).await;
    let mut answer = String::new();
    for _ in 0..200 {
        answer = post("PostToolUseFailure", call_of("2", "false")).await;
        if answer.contains("Own work") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(answer.contains(r#""hookEventName":"PostToolUseFailure""#), "{answer}");
    assert!(rx.try_recv().is_err(), "nor are what calls gave");

    // The last hook of a turn: it goes on, so it is no stop for reframe.
    git(&repo.0, &["switch", "-qc", "topic"]);
    post("PreToolUse", call.clone()).await;
    assert_eq!(rx.recv().await.unwrap().event, "PreToolUse");
    commit();
    post("PostToolUse", call).await;
    let mut passed_on = String::new();
    for _ in 0..200 {
        answer = post("Stop", json!({})).await;
        passed_on = rx.recv().await.unwrap().event;
        if answer.contains("Own work") {
            break;
        }
        assert_eq!(passed_on, "Stop");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(answer.contains("topic"), "{answer}");
    assert_eq!(passed_on, crate::hooks::STAGE_REMINDER_EVENT);
}
