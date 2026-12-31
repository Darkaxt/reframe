use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const CHILD_SENTINEL: &str = "REFRAME_HOST_WORKTREE_LIFECYCLE_CHILD";
const CHILD_MARKER: &str = "REFRAME_HOST_WORKTREE_LIFECYCLE_MARKER";
const FULL_TEST_NAME: &str = "agent::tests::worktree::worktree_host_lifecycle_enter_preview_refuse_keep_and_reopen";
const SLUG: &str = "host-check";
const BRANCH: &str = "worktree-host-check";

pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git")
}

fn git_cmd(dir: &Path, args: &[&str]) -> String {
    let out = git_output(dir, args);
    assert!(
        out.status.success(),
        "git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn has_json_receipt(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            has_json_receipt(&path)
        } else {
            path.extension().and_then(|e| e.to_str()) == Some("json")
        }
    })
}

#[derive(Clone, Copy)]
enum ExpectedApproval {
    EnterCreate,
    EnterReenter,
    ExitKeep,
}

impl ExpectedApproval {
    fn matches(self, data: &Value) -> bool {
        let input = &data["input"];
        match self {
            Self::EnterCreate => {
                data["name"] == "EnterWorktree"
                    && input["action"] == "create a Git worktree and work in it"
                    && input["name"] == SLUG
                    && input["worktreeBranch"] == BRANCH
                    && input["network"] == "None"
                    && input["basedOnLocalHead"] == true
            }
            Self::EnterReenter => {
                data["name"] == "EnterWorktree"
                    && input["action"] == "return to a kept worktree"
                    && input["name"] == SLUG
                    && input["worktreeBranch"] == BRANCH
                    && input["setup"] == "None. No fetch, hook or file copy runs."
            }
            Self::ExitKeep => {
                data["name"] == "ExitWorktree"
                    && input["action"] == "leave the worktree and keep it on disk"
                    && input["worktreeBranch"] == BRANCH
            }
        }
    }
}

struct TurnOutcome {
    approvals: usize,
    last_status: Option<Value>,
    error: Option<String>,
    local: Option<String>,
}

struct Fixture {
    agents: Agents,
    tx: UnboundedSender<Input>,
    rx: tokio::sync::mpsc::UnboundedReceiver<Input>,
    conn: u64,
    session_id: String,
    conversation: String,
    instance: u64,
    repo: String,
    profile: String,
}

impl Fixture {
    fn new(repo: &Path, profile: &Path) -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            agents: Agents::new(fs::canonicalize(profile).ok()),
            tx,
            rx,
            conn: 1,
            session_id: uuid::Uuid::new_v4().to_string(),
            conversation: uuid::Uuid::new_v4().to_string(),
            instance: 1,
            repo: repo.to_string_lossy().into_owned(),
            profile: profile.to_string_lossy().into_owned(),
        }
    }

    fn base_params(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "instance": self.instance,
            "conversation": self.conversation,
            "cwd": self.repo,
            "profile": self.profile,
            "provider": "chatgpt",
            "model": "codexplan",
        })
    }

    fn open(&mut self, resume: bool) -> Value {
        let mut params = self.base_params();
        params["resume"] = json!(resume);
        self.agents
            .request(self.conn, "open", &params, self.tx.clone())
            .expect("open session")
    }

    fn dispose_and_reopen(&mut self) -> Value {
        self.agents.dispose(&self.session_id, Some(self.instance));
        self.instance += 1;
        self.open(true)
    }

    async fn submit(&mut self, text: &str, interactive: bool, expected: Option<ExpectedApproval>) -> TurnOutcome {
        let mut params = self.base_params();
        params["text"] = json!(text);
        params["interactive"] = json!(interactive);
        self.agents
            .request(self.conn, "submit", &params, self.tx.clone())
            .expect("submit turn");

        let mut approvals = 0usize;
        let mut last_status = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let input = tokio::time::timeout_at(deadline, self.rx.recv())
                .await
                .expect("timed out waiting for agent turn event")
                .expect("host input channel closed");
            let Input::Agent(ev) = input else {
                continue;
            };
            let Some(msg) = self.agents.event(ev) else {
                continue;
            };
            let data = &msg["data"];
            match data["kind"].as_str() {
                Some("status") => last_status = Some(data.clone()),
                Some("approve") => {
                    let rule = expected.unwrap_or_else(|| panic!("unexpected approval prompt: {data}"));
                    assert_eq!(approvals, 0, "unexpected extra approval prompt: {data}");
                    assert!(rule.matches(data), "approval prompt did not match fixture: {data}");
                    approvals += 1;
                    let token = data["token"].as_u64().expect("approval token");
                    self.agents
                        .request(
                            self.conn,
                            "answer",
                            &json!({
                                "sessionId": self.session_id,
                                "instance": self.instance,
                                "token": token,
                                "approved": true,
                            }),
                            self.tx.clone(),
                        )
                        .expect("answer approval");
                }
                Some("done") => {
                    return TurnOutcome {
                        approvals,
                        last_status,
                        error: data["error"].as_str().map(str::to_owned),
                        local: data["local"].as_str().map(str::to_owned),
                    };
                }
                _ => {}
            }
        }
    }

    async fn exit_preview(&mut self) -> Value {
        let mut params = self.base_params();
        params["interactive"] = json!(true);
        let ack = self
            .agents
            .request(self.conn, "exitPreview", &params, self.tx.clone())
            .expect("dispatch exitPreview");
        let request_id = ack["requestId"].as_u64().expect("requestId");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let input = tokio::time::timeout_at(deadline, self.rx.recv())
                .await
                .expect("timed out waiting for exitPreview event")
                .expect("host input channel closed");
            let Input::Agent(ev) = input else {
                continue;
            };
            let Some(msg) = self.agents.event(ev) else {
                continue;
            };
            let data = &msg["data"];
            if data["kind"] == "exitPreview" && data["requestId"] == request_id {
                assert!(data["error"].is_null(), "exitPreview failed: {:?}", data["error"]);
                return data["result"].clone();
            }
        }
    }
}

async fn run_lifecycle_child() {
    let tmp = TempDir::new("reframe-host-wt-run");
    let repo = tmp.path().join("repo");
    let profile = tmp.path().join("profile");
    fs::create_dir_all(&repo).expect("create repo dir");
    fs::create_dir_all(&profile).expect("create profile dir");

    git_cmd(&repo, &["init", "-b", "main"]);
    fs::write(repo.join(".gitignore"), "*.tmp\n").expect("write .gitignore");
    fs::write(repo.join("README.md"), "initial\n").expect("write README.md");
    git_cmd(&repo, &["add", ".gitignore", "README.md"]);
    git_cmd(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-m",
            "init",
        ],
    );
    let initial_head = git_cmd(&repo, &["rev-parse", "HEAD"]);
    let initial_git_config = fs::read(repo.join(".git").join("config")).expect("read .git/config");

    let mut fx = Fixture::new(&repo, &profile);

    // 1. Open fresh session at launch folder.
    assert_eq!(fx.open(false)["worktree"]["state"], "none");

    // 2. T13: Non-interactive/queued submit refuses without prompting or creating a checkout/ref.
    let queued = fx.submit(&format!("/worktree enter {SLUG}"), false, None).await;
    let queued_err = queued.error.expect("non-interactive enter must refuse");
    assert!(
        queued_err.contains("interactive main session") && queued_err.contains("Nothing changed and nothing is queued"),
        "unexpected non-interactive refusal: {queued_err}"
    );
    assert_eq!(queued.approvals, 0);
    assert!(
        !repo.join(".openclaude").join("worktrees").join(SLUG).exists(),
        "non-interactive refusal must not create checkout"
    );
    assert!(
        !git_output(&repo, &["rev-parse", "--verify", &format!("refs/heads/{BRANCH}")])
            .status
            .success(),
        "non-interactive refusal must not create branch"
    );

    // 3. T7/T10: Interactive enter creates worktree, moves effective root, and updates status.
    let entered = fx
        .submit(
            &format!("/worktree enter {SLUG}"),
            true,
            Some(ExpectedApproval::EnterCreate),
        )
        .await;
    assert_eq!(entered.error, None, "interactive enter failed");
    assert_eq!(entered.approvals, 1);
    let entered_status = entered.last_status.expect("enter status event");
    assert_eq!(entered_status["worktree"]["state"], "active");
    assert_eq!(entered_status["worktree"]["name"], SLUG);
    assert_eq!(entered_status["worktree"]["branch"], BRANCH);
    let wt_path = PathBuf::from(entered_status["worktree"]["path"].as_str().expect("worktree path"));
    assert!(wt_path.is_dir(), "worktree directory missing on disk");
    assert_eq!(
        fs::read_to_string(wt_path.join("README.md"))
            .expect("read worktree README")
            .trim(),
        "initial"
    );
    assert_eq!(
        git_cmd(&repo, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        initial_head
    );

    // 4. T7/T10/T20: Next turn reports active worktree status/cwd and leaves shared .git/config intact.
    let status_turn = fx.submit("/worktree status", true, None).await;
    assert_eq!(status_turn.error, None);
    let next_status = status_turn.last_status.expect("next turn status");
    assert_eq!(next_status["worktree"]["state"], "active");
    assert_eq!(next_status["worktree"]["path"], wt_path.to_string_lossy().as_ref());
    let status_text = status_turn.local.expect("/worktree status local output");
    assert!(status_text.contains(SLUG) && status_text.contains(BRANCH));
    assert_eq!(
        fs::read(repo.join(".git").join("config")).expect("re-read .git/config"),
        initial_git_config,
        "shared .git/config was mutated"
    );

    // 5. T8/T11: Dirty + ignored files reported by exitPreview while lease is held.
    let dirty_file = wt_path.join("dirty.txt");
    let ignored_file = wt_path.join("ignored.tmp");
    fs::write(&dirty_file, "uncommitted\n").expect("write dirty file");
    fs::write(&ignored_file, "ignored\n").expect("write ignored file");

    let preview = fx.exit_preview().await;
    assert_eq!(preview["active"], true);
    assert_eq!(preview["state"], "changed");
    assert_eq!(preview["canRemove"], true);
    assert_eq!(preview["discardRequired"], true);
    assert_eq!(preview["files"], 1);
    assert_eq!(preview["ignored"], 1);
    assert_eq!(preview["commits"], 0);
    assert_eq!(preview["branch"], BRANCH);

    // 6. T8/T9: Remove without --discard refuses before approval and preserves checkout, files, ref, and active state.
    let refused = fx.submit("/worktree remove", true, None).await;
    let refused_err = refused.error.expect("/worktree remove without --discard must refuse");
    assert!(
        refused_err.contains("discard_changes: true")
            && refused_err.contains("uncommitted file")
            && refused_err.contains("ignored file"),
        "unexpected dirty refusal: {refused_err}"
    );
    assert_eq!(refused.approvals, 0);
    assert!(dirty_file.is_file() && ignored_file.is_file());
    assert_eq!(
        git_cmd(&repo, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        initial_head
    );
    assert_eq!(
        refused.last_status.expect("status after refused remove")["worktree"]["state"],
        "active"
    );

    // 7. T9/T10/T14: Keep returns to launch folder, preserves checkout/ref, and writes isolated receipt.
    let kept = fx
        .submit("/worktree keep", true, Some(ExpectedApproval::ExitKeep))
        .await;
    assert_eq!(kept.error, None, "keep failed");
    assert_eq!(kept.approvals, 1);
    assert_eq!(
        kept.last_status.expect("status after keep")["worktree"]["state"],
        "none"
    );
    assert!(dirty_file.is_file() && ignored_file.is_file());
    assert_eq!(
        git_cmd(&repo, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        initial_head
    );
    let receipt_root = PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("child LOCALAPPDATA"))
        .join("ReframeAgent")
        .join("worktrees");
    assert!(
        has_json_receipt(&receipt_root),
        "expected isolated keep receipt under {}",
        receipt_root.display()
    );

    // 8. T10/T14: Dispose, re-open from original launch folder, and re-enter kept worktree.
    let reopened = fx.dispose_and_reopen();
    assert_eq!(reopened["worktree"]["state"], "none");
    assert!(
        reopened["worktree"]["retained"]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item["name"] == SLUG)),
        "expected kept worktree in retained list: {:?}",
        reopened["worktree"]
    );

    let reentered = fx
        .submit(
            &format!("/worktree enter {SLUG}"),
            true,
            Some(ExpectedApproval::EnterReenter),
        )
        .await;
    assert_eq!(reentered.error, None, "re-entering kept worktree failed");
    assert_eq!(reentered.approvals, 1);
    let reentered_status = reentered.last_status.expect("status after re-enter");
    assert_eq!(reentered_status["worktree"]["state"], "active");
    assert_eq!(reentered_status["worktree"]["path"], wt_path.to_string_lossy().as_ref());
    assert_eq!(
        fs::read_to_string(&dirty_file).expect("dirty file").trim(),
        "uncommitted"
    );
    assert_eq!(
        fs::read_to_string(&ignored_file).expect("ignored file").trim(),
        "ignored"
    );
    assert_eq!(
        git_cmd(&repo, &["rev-parse", &format!("refs/heads/{BRANCH}")]),
        initial_head
    );

    // Release session leases before TempDir drops.
    fx.agents.dispose(&fx.session_id, Some(fx.instance));
    drop(fx);
}

#[test]
fn worktree_host_lifecycle_enter_preview_refuse_keep_and_reopen() {
    if std::env::var_os(CHILD_SENTINEL).is_some() {
        let marker = PathBuf::from(std::env::var_os(CHILD_MARKER).expect("child marker path"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("build tokio runtime");
        rt.block_on(run_lifecycle_child());
        fs::write(&marker, "ok").expect("write child success marker");
        return;
    }

    let env_root = TempDir::new("reframe-host-wt-env");
    let local_app_data = env_root.path().join("local");
    let app_data = env_root.path().join("roaming");
    let home = env_root.path().join("home");
    let empty_global = env_root.path().join("gitconfig-empty");
    let marker = env_root.path().join("done.marker");
    for dir in [&local_app_data, &app_data, &home] {
        fs::create_dir_all(dir).expect("create isolated env dir");
    }
    fs::write(&empty_global, "").expect("create empty global gitconfig");

    let exe = std::env::current_exe().expect("current test executable");
    let mut child = Command::new(exe)
        .args(["--exact", FULL_TEST_NAME, "--nocapture"])
        .env(CHILD_SENTINEL, "1")
        .env(CHILD_MARKER, &marker)
        .env("LOCALAPPDATA", &local_app_data)
        .env("APPDATA", &app_data)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &empty_global)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn isolated worktree lifecycle child");

    let pid = child.id();
    let start = reframe_conpty::process_start(pid).and_then(|s| s.parse::<u64>().ok());
    let (done_tx, done_rx) = mpsc::sync_channel(1);
    let waiter = std::thread::spawn(move || {
        let status = child.wait();
        let _ = done_tx.send(status);
    });

    let status = match done_rx.recv_timeout(Duration::from_secs(90)) {
        Ok(res) => {
            let _ = waiter.join();
            res.expect("wait for isolated child test")
        }
        Err(_) => {
            let terminated = start.is_some_and(|s| reframe_conpty::terminate(pid, s));
            let wait = match done_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(res) => {
                    let _ = waiter.join();
                    format!("wait returned ({res:?})")
                }
                Err(err) => format!("no wait result ({err:?})"),
            };
            panic!("isolated worktree lifecycle child (pid {pid}) timed out after 90s (terminated={terminated}, wait={wait})");
        }
    };
    assert!(
        status.success(),
        "isolated worktree lifecycle child failed (status={:?})",
        status.code(),
    );
    assert_eq!(
        fs::read_to_string(&marker).ok().as_deref(),
        Some("ok"),
        "isolated child exited 0 without writing success marker (check --exact test name)"
    );
}
