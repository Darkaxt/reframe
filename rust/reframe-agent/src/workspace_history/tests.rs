//! Source-only focused unit tests for `workspace_history` (T16, T18, and
//! transactional switch/rollback).

use super::*;
use crate::{history::History, process::worktree::run_git, Provider, Session, Ui};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};
use uuid::Uuid;

struct DummyUi {
    approve: bool,
}

impl Ui for DummyUi {
    fn delta(&mut self, _text: &str) -> Result<(), String> {
        Ok(())
    }
    fn approve(&mut self, _name: &str, _input: &Value) -> bool {
        self.approve
    }
}

fn test_provider() -> Provider {
    Provider::new("chatgpt", "gpt-5.6-sol", None).unwrap()
}

fn git_ok(dir: &Path, args: &[&str]) {
    let cancel = AtomicBool::new(false);
    let out = run_git(dir, args, true, Duration::from_secs(30), &cancel, 64 * 1024).unwrap();
    assert!(out.success(), "git {:?} failed: {}", args, out.stderr_lossy());
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git_ok(dir, &["init", "-b", "main"]);
    git_ok(dir, &["config", "user.name", "Test"]);
    git_ok(dir, &["config", "user.email", "test@example.invalid"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git_ok(dir, &["add", "README.md"]);
    git_ok(dir, &["commit", "-m", "initial"]);
}

fn write_session(store: &Path, cwd: &Path, provider: &str, prompt: &str) -> Uuid {
    let id = Uuid::new_v4();
    let path = store.join(format!("{id}.jsonl"));
    let mut h = History::open(&path, cwd, provider, false).unwrap();
    h.append(provider, json!({"role":"user","content":prompt}), "").unwrap();
    h.append(provider, json!({"role":"assistant","content":"acknowledged"}), "")
        .unwrap();
    id
}

#[test]
fn exact_selection_ignores_prompt_mentions_and_does_not_hide_duplicate_titles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let chosen = write_session(root, root, "chatgpt", "chosen");
    let quoted = write_session(root, root, "chatgpt", &chosen.to_string());
    for id in [chosen, quoted] {
        let path = root.join(format!("{id}.jsonl"));
        let raw = fs::read_to_string(&path).unwrap();
        let (first, rest) = raw.split_once('\n').unwrap();
        let mut row: Value = serde_json::from_str(first).unwrap();
        row["customTitle"] = json!("Review Notes");
        fs::write(path, format!("{row}\n{rest}")).unwrap();
    }
    let cancel = AtomicBool::default();
    let filter = HistoryFilter {
        query: Some(chosen.to_string()),
        ..HistoryFilter::default()
    };
    let exact = list_sessions(root, root, &filter, &cancel).unwrap();
    assert_eq!(exact.iter().map(|s| s.id).collect::<Vec<_>>(), vec![chosen]);
    write_session(root, root, "chatgpt", "Review Notes");
    let page = |offset, query: Option<String>| {
        let paged = HistoryFilter {
            limit: Some(1),
            offset,
            query,
            ..HistoryFilter::default()
        };
        select_sessions(root, root, &paged, Some("review notes"), &cancel).unwrap()
    };
    let first = page(0, None);
    let second = page(1, None);
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert!(page(2, None).is_empty());
    assert_ne!(first[0].id, second[0].id);
    assert!([first[0].id, second[0].id].contains(&chosen));
    assert!([first[0].id, second[0].id].contains(&quoted));
    let ids = |rows: Vec<SessionSummary>| rows.into_iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(page(0, filter.query.clone())), vec![chosen]);
    assert!(page(1, filter.query.clone()).is_empty());
    assert_eq!(ids(page(0, Some("CHOSEN".into()))), vec![chosen]);
    assert!(page(0, Some("does not match either".into())).is_empty());
    assert!(select_sessions(root, root, &filter, Some("chosen"), &cancel)
        .unwrap()
        .is_empty());
    let wrong_provider = HistoryFilter {
        provider: Some("claude".into()),
        ..filter
    };
    assert!(
        select_sessions(root, root, &wrong_provider, Some(&chosen.to_string()), &cancel)
            .unwrap()
            .is_empty()
    );
}

#[cfg(windows)]
#[test]
fn archived_uuid_filter_matches_the_id_not_another_archived_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("agent-sessions");
    fs::create_dir(&store).unwrap();
    fs::write(root.join("threads.json"), r#"{"threads":[]}"#).unwrap();
    let chosen = write_session(&store, root, "chatgpt", "chosen");
    let quoted = write_session(&store, root, "chatgpt", &format!("quoted {chosen}"));
    let cancel = AtomicBool::default();
    let mut filter = HistoryFilter {
        scope: HistoryScope::CurrentWorkspace,
        ..HistoryFilter::default()
    };
    for row in list_sessions(&store, root, &filter, &cancel).unwrap() {
        set_session_archived(
            &store,
            root,
            &ArchiveRequest {
                id: row.id,
                scope: filter.scope,
                selection_token: row.selection_token,
                active_conversation: None,
                archived: true,
                confirmed: true,
            },
            &cancel,
        )
        .unwrap();
    }
    let ids = |filter: &HistoryFilter| {
        list_archived_sessions(&store, root, filter, &cancel)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>()
    };
    filter.query = Some(format!(" {} ", chosen.to_string().to_uppercase()));
    assert_eq!(ids(&filter), vec![chosen]);
    filter.query = Some("quoted".into());
    assert_eq!(ids(&filter), vec![quoted]);
}

#[test]
fn fork_alias_and_explicit_names_cannot_be_mistaken_for_message_cuts() {
    let id = Uuid::new_v4();
    assert_eq!(parse_branch_command("/fork").unwrap(), Some(BranchRequest::default()));
    assert_eq!(
        parse_branch_command("/branch Review notes")
            .unwrap()
            .unwrap()
            .name
            .as_deref(),
        Some("Review notes")
    );
    assert_eq!(
        parse_branch_command(&format!("/fork {id} --before")).unwrap(),
        Some(BranchRequest {
            name: None,
            at: Some(id),
            before: true
        })
    );
    assert_eq!(
        parse_branch_command(&format!("/branch --name {id}"))
            .unwrap()
            .unwrap()
            .name,
        Some(id.to_string())
    );
    assert!(parse_branch_command("/branch --before").is_err());
}

#[test]
fn sibling_discovery_finds_a_and_b_excludes_unrelated_c_and_separates_all_projects_handoff() {
    let temp = tempfile::tempdir().unwrap();
    let store = temp.path().join("sessions");
    fs::create_dir_all(&store).unwrap();

    let repo_a = temp.path().join("repo-a");
    let repo_b = temp.path().join("repo-b-worktree");
    let repo_c = temp.path().join("repo-c-unrelated");
    init_repo(&repo_a);
    git_ok(
        &repo_a,
        &["worktree", "add", "-b", "worktree-b", &repo_b.display().to_string()],
    );
    init_repo(&repo_c);

    let id_a = write_session(&store, &repo_a, "chatgpt", "alpha task");
    let id_b = write_session(&store, &repo_b, "chatgpt", "beta sibling task");
    let id_c = write_session(&store, &repo_c, "chatgpt", "gamma unrelated task");

    let cancel = AtomicBool::new(false);

    // Default VerifiedSiblings from A finds A and B, never C.
    let siblings = list_sessions(&store, &repo_a, &HistoryFilter::default(), &cancel).unwrap();
    let sibling_ids: Vec<Uuid> = siblings.iter().map(|s| s.id).collect();
    assert!(sibling_ids.contains(&id_a));
    assert!(sibling_ids.contains(&id_b));
    assert!(!sibling_ids.contains(&id_c));

    // CurrentWorkspace from A finds only A.
    let current_only = list_sessions(
        &store,
        &repo_a,
        &HistoryFilter {
            scope: HistoryScope::CurrentWorkspace,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(current_only.len(), 1);
    assert_eq!(current_only[0].id, id_a);

    // Exact ID lookup respects scope.
    assert!(
        find_session_by_id(&store, &repo_a, id_b, HistoryScope::VerifiedSiblings, &cancel)
            .unwrap()
            .is_some()
    );
    assert!(
        find_session_by_id(&store, &repo_a, id_c, HistoryScope::VerifiedSiblings, &cancel)
            .unwrap()
            .is_none()
    );

    // AllProjects finds A, B, and C, and hands off B and C with SwitchDirectory.
    let all = list_sessions(
        &store,
        &repo_a,
        &HistoryFilter {
            scope: HistoryScope::AllProjects,
            ..Default::default()
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(all.len(), 3);
    let summary_b = all.iter().find(|s| s.id == id_b).unwrap();
    let summary_c = all.iter().find(|s| s.id == id_c).unwrap();
    match plan_handoff(summary_b, HistoryScope::AllProjects) {
        HandoffPlan::SwitchDirectory {
            is_same_repo_sibling,
            command,
            ..
        } => {
            assert!(is_same_repo_sibling);
            assert!(command.contains(&id_b.to_string()));
        }
        other => panic!("expected SwitchDirectory for B in AllProjects, got {other:?}"),
    }
    let mut tricky = summary_c.clone();
    tricky.recorded_cwd = PathBuf::from(r"D:\Workspace A & B's (demo) %test% $scratch");
    tricky.transcript_path = PathBuf::from(r"D:\Profile A & B's (demo)\original.jsonl");
    match plan_handoff(&tricky, HistoryScope::AllProjects) {
        HandoffPlan::SwitchDirectory {
            destination,
            command,
            is_same_repo_sibling,
            ..
        } => {
            assert!(!is_same_repo_sibling);
            assert_eq!(destination, tricky.recorded_cwd);
            assert!(command.contains(r"Original transcript: D:\Profile A & B's (demo)\original.jsonl"));
            assert!(command.contains(r"D:\Workspace A & B's (demo) %test% $scratch"));
            assert!(command.contains("Recorded provider: \"chatgpt\""));
            assert!(command.contains("Model: <MODEL_ID>"));
            assert_eq!(
                command.lines().last(),
                Some("& reframe-agent.exe --provider (Read-Host 'Provider') --model (Read-Host 'Model ID') --resume (Read-Host 'Absolute original transcript path')")
            );
        }
        other => panic!("expected SwitchDirectory for C in AllProjects, got {other:?}"),
    }

    // Read-only replay reads sibling B without acquiring a lock, and rejects unrelated C in VerifiedSiblings.
    let replay = replay_session(&store, &repo_a, id_b, HistoryScope::VerifiedSiblings, &cancel).unwrap();
    assert_eq!(replay.summary.id, id_b);
    assert_eq!(replay.messages.len(), 2);
    assert!(replay_session(&store, &repo_a, id_c, HistoryScope::VerifiedSiblings, &cancel).is_err());

    // Shared command layer lists A & B by default and rejects unrelated C on report.
    let listed = run_history_command(&store, &repo_a, "list", &cancel).unwrap();
    assert_eq!(listed.json["kind"], "list");
    assert_eq!(listed.json["count"], 2);
    assert!(run_history_command(&store, &repo_a, &format!("report {id_c}"), &cancel).is_err());
    let replayed = run_history_command(&store, &repo_a, &format!("replay {id_b}"), &cancel).unwrap();
    assert_eq!(replayed.json["kind"], "replay");
}

#[test]
fn worktree_report_projects_active_cleared_and_hook_states_with_redaction() {
    let temp = tempfile::tempdir().unwrap();
    let store = temp.path().join("sessions");
    let workspace = temp.path().join("ws");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&workspace).unwrap();

    let id = Uuid::new_v4();
    let path = store.join(format!("{id}.jsonl"));
    let mut h = History::open(&path, &workspace, "chatgpt", false).unwrap();

    // Active Git worktree row with a synthetic token in a field to verify redaction.
    h.append(
        "chatgpt",
        json!({
            "version": 1,
            "active": {
                "slug": "feat/demo",
                "effective_root": "D:/worktrees/feat+demo",
                "branch": "worktree-feat+demo",
                "backend": "git",
                "role": "owner",
                "original_cwd": workspace.display().to_string(),
                "original_branch": "main",
                "original_head": "2fb88b8f9820f2cb2a3fc3389091feb118ca4e78",
                "original_head_commit": "2fb88b8f9820f2cb2a3fc3389091feb118ca4e78"
            },
            "operation": null,
            "retained": [],
            "receipt": {
                "outcome": "entered with api_key=fixture_secret_12345"
            }
        }),
        "agent_worktree",
    )
    .unwrap();

    // Cleared hook-backed row (no branch or baseline commit).
    h.append(
        "chatgpt",
        json!({
            "version": 1,
            "active": null,
            "operation": null,
            "retained": [],
            "receipt": {
                "outcome": "kept",
                "worktree": {
                    "name": "hook-wt",
                    "path": "D:/hook-wt",
                    "branch": null,
                    "backend": "hook",
                    "role": "owner",
                    "originalCwd": workspace.display().to_string(),
                    "originalBranch": null,
                    "originalHead": null,
                    "baselineCommit": null
                }
            }
        }),
        "agent_worktree",
    )
    .unwrap();
    drop(h);

    let cancel = AtomicBool::new(false);
    let report = build_worktree_report(&store, &workspace, id, HistoryScope::VerifiedSiblings, &cancel).unwrap();
    assert_eq!(report.history.len(), 2);
    assert_eq!(report.history[0]["state"], "active");
    assert_eq!(report.current.as_ref().unwrap()["state"], "cleared");
    assert_eq!(report.current.as_ref().unwrap()["backend"], "hook");

    let json_out = render_worktree_report(&report, ReportFormat::Json).unwrap();
    let md_out = render_worktree_report(&report, ReportFormat::Markdown).unwrap();

    for rendered in [&json_out, &md_out] {
        assert!(!rendered.contains("fixture_secret_12345"));
        assert!(rendered.contains("2fb88b8f9820f2cb2a3fc3389091feb118ca4e78"));
        assert!(rendered.contains("hook-wt"));
    }
    assert!(md_out.contains("# Worktree Report"));
    assert!(md_out.contains("## Worktree History (2)"));
}

#[test]
fn switches_configure_inline_hooks_and_bare_before_opening_target() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let source = write_session(root, root, "chatgpt", "Discuss ownership");
    let target = write_session(root, root, "chatgpt", "Other session");
    let cancel = Arc::new(AtomicBool::default());
    let mut ui = DummyUi { approve: true };
    let current = Session::open(
        root,
        &root.join(format!("{source}.jsonl")),
        true,
        test_provider(),
        cancel.clone(),
    )
    .unwrap();
    let config = root.join("switch-settings.json");
    fs::write(&config, r#"{"worktreeHookPlugins":["test-switch-hooks@inline"]}"#).unwrap();
    let plugin_dir = root.join("test-switch-hooks");
    fs::create_dir_all(plugin_dir.join(".claude-plugin")).unwrap();
    fs::write(
        plugin_dir.join(".claude-plugin/plugin.json"),
        json!({
            "name":"test-switch-hooks",
            "hooks":{"WorktreeCreate":[{"hooks":[{"type":"command","command":"echo never executed"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    let options = [
        SwitchOptions {
            plugin_dirs: vec![plugin_dir],
            bare: false,
        },
        SwitchOptions {
            plugin_dirs: Vec::new(),
            bare: true,
        },
    ];
    for (options, expected_title) in options
        .iter()
        .zip(["Discuss ownership (Branch)", "Discuss ownership (Branch 2)"])
    {
        let resume = prepare_resume_switch_with_options(
            Some(&current),
            root,
            target,
            root,
            test_provider(),
            Some(&config),
            cancel.clone(),
            options,
            &mut ui,
        )
        .unwrap();
        assert_eq!(resume.session().simple_mode(), options.bare);
        drop(resume);
        let destination = Uuid::new_v4();
        let branch = prepare_branch_switch_with_options(
            &current,
            root,
            destination,
            &BranchRequest::default(),
            test_provider(),
            Some(&config),
            cancel.clone(),
            options,
            &mut ui,
        )
        .unwrap();
        assert_eq!(branch.session().simple_mode(), options.bare);
        assert_eq!(branch.branch_title(), Some(expected_title));
        assert_eq!(branch.session().history.messages.len(), 2);
        drop(branch.commit());
        let saved = find_session_by_id(root, root, destination, HistoryScope::CurrentWorkspace, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(saved.title.as_deref(), Some(expected_title));
        let raw = fs::read_to_string(saved.transcript_path).unwrap();
        let first: Value = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert_eq!(first["sessionBranch"]["branchedFromSessionId"], source.to_string());
    }
}

#[test]
fn switch_rejects_unavailable_target_and_keeps_prior_session_working_on_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let store = temp.path().join("sessions");
    let ws_a = temp.path().join("ws-a");
    let ws_b = temp.path().join("ws-b");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&ws_a).unwrap();
    fs::create_dir_all(&ws_b).unwrap();

    let id_a = write_session(&store, &ws_a, "chatgpt", "session A");
    let id_b = write_session(&store, &ws_b, "chatgpt", "session B");
    let missing_id = Uuid::new_v4();

    let cancel = Arc::new(AtomicBool::new(false));
    let mut ui = DummyUi { approve: true };
    let mut session_a = Session::open(
        &ws_a,
        &store.join(format!("{id_a}.jsonl")),
        true,
        test_provider(),
        cancel.clone(),
    )
    .unwrap();
    session_a.configure(None, &mut ui).unwrap();

    // Unavailable target fails cleanly; session_a remains usable.
    let err = prepare_resume_switch(
        Some(&session_a),
        &store,
        missing_id,
        &ws_a,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .err()
    .unwrap();
    assert!(err.contains("not found"));

    // Mismatched workspace fails recorded-workspace validation.
    assert!(prepare_resume_switch(
        Some(&session_a),
        &store,
        id_b,
        &ws_a,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .is_err());

    // ws_b is an unrelated non-Git directory, so in-place resume from ws_a is rejected.
    let unrelated_err = prepare_resume_switch(
        Some(&session_a),
        &store,
        id_b,
        &ws_b,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .err()
    .unwrap();
    assert!(unrelated_err.contains("unrelated project"));

    // A second session in ws_a can be prepared, mutated via session_mut, and rolled back.
    let id_a2 = write_session(&store, &ws_a, "chatgpt", "session A2");
    let mut prepared = prepare_resume_switch(
        Some(&session_a),
        &store,
        id_a2,
        &ws_a,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .unwrap();
    assert_eq!(prepared.target_launch_root(), ws_a.as_path());
    assert_eq!(prepared.session_mut().status()["kind"], "status");
    drop(prepared);

    // Prior session is still healthy after rollback.
    assert_eq!(session_a.status()["kind"], "status");

    // Competing lock on branch destination fails cleanly without deleting existing files.
    let competing_id = Uuid::new_v4();
    let competing_path = store.join(format!("{competing_id}.jsonl"));
    fs::write(&competing_path, "existing\n").unwrap();
    let competing_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(competing_path.with_extension("lock"))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&competing_lock).unwrap();
    let source_text = fs::read_to_string(store.join(format!("{id_a}.jsonl"))).unwrap();
    let assistant_uuid = source_text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|r| r["type"] == "assistant")
        .unwrap()["uuid"]
        .as_str()
        .unwrap()
        .to_owned();
    let branch_err = prepare_branch_switch(
        &session_a,
        &store,
        competing_id,
        &assistant_uuid,
        false,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .err()
    .unwrap();
    assert!(branch_err.contains("in use"));
    assert_eq!(fs::read_to_string(&competing_path).unwrap(), "existing\n");
    drop(competing_lock);

    // Normal branch rollback removes the unreplaced newly published branch file.
    let rollback_id = Uuid::new_v4();
    let rollback_path = store.join(format!("{rollback_id}.jsonl"));
    let prepared_branch = prepare_branch_switch(
        &session_a,
        &store,
        rollback_id,
        &assistant_uuid,
        false,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .unwrap();
    assert!(rollback_path.is_file());
    drop(prepared_branch);
    assert!(!rollback_path.exists());

    // External replacement at the branch path before rollback is preserved untouched.
    let replaced_id = Uuid::new_v4();
    let replaced_path = store.join(format!("{replaced_id}.jsonl"));
    let moved_aside = store.join(format!("{replaced_id}.moved"));
    let prepared_replaced = prepare_branch_switch(
        &session_a,
        &store,
        replaced_id,
        &assistant_uuid,
        false,
        test_provider(),
        None,
        cancel.clone(),
        &mut ui,
    )
    .unwrap();
    fs::rename(&replaced_path, &moved_aside).unwrap();
    fs::write(&replaced_path, "external replacement\n").unwrap();
    drop(prepared_replaced);
    assert_eq!(fs::read_to_string(&replaced_path).unwrap(), "external replacement\n");
}

#[test]
fn history_and_replay_attribute_reminders_by_record_origin_not_text() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let id = Uuid::new_v4();
    let path = root.join(format!("{id}.jsonl"));
    let cancel = AtomicBool::new(false);
    let mut history = History::open(&path, root, "chatgpt", false).unwrap();
    let notice = "<system-reminder>Working directory changed.</system-reminder>";
    let prompt = "<system-reminder>Can you explain this directory?</system-reminder>";
    let text = |content: &str| json!({"role": "user", "content": [{"type": "text", "text": content}]});
    history
        .append("chatgpt", text(notice), "agent_worktree_notice")
        .unwrap();

    let check = |preview: Option<&str>, requests: usize, branch_base: &str| {
        let list = run_history_command_host(root, root, "list --current", &cancel).unwrap();
        assert_eq!(list.json["sessions"][0]["preview"], json!(preview));
        assert_eq!(
            store::branch_title_parts(root, &path, id, &cancel).unwrap().0,
            branch_base
        );
        let args = format!("replay {id} --current");
        let terminal = run_history_command(root, root, &args, &cancel).unwrap();
        let host = run_history_command_host(root, root, &args, &cancel).unwrap();
        assert_eq!(terminal.json, host.json);
        assert_eq!(host.json["summary"]["userRequests"], requests);
        assert_eq!(host.json["steps"][0]["kind"], "system");
        assert_eq!(host.json["steps"][0]["role"], "system");
        assert_eq!(host.json["steps"][0]["preview"], notice);
        assert!(terminal.text.contains("Step 1 · system"));
        host.json
    };
    let move_only = fs::read_to_string(&path).unwrap();
    let report = || {
        run_history_command_host(root, root, &format!("report {id} --current"), &cancel)
            .unwrap()
            .json
    };
    let move_report = report();
    check(None, 0, "Conversation");
    assert_eq!(fs::read_to_string(&path).unwrap(), move_only);

    history.append("chatgpt", text("hook context"), "agent_hook").unwrap();
    history
        .append("chatgpt", text("diagnostic context"), "agent_diagnostics")
        .unwrap();
    history.append("chatgpt", text(prompt), "").unwrap();
    let page = check(Some(prompt), 1, prompt);
    assert_eq!(report(), move_report);
    assert_eq!(page["steps"][1]["role"], "system");
    assert_eq!(page["steps"][2]["role"], "system");
    assert_eq!(page["steps"][3]["kind"], "user");
    assert_eq!(page["steps"][3]["role"], "user");
    assert_eq!(page["steps"][3]["preview"], prompt);
}

#[test]
fn replay_attaches_actual_outer_uuid_after_compaction_and_overrides_nested_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("agent-sessions");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir_all(&ws).unwrap();

    let session_id = Uuid::new_v4();
    let pre_uuid = Uuid::new_v4().to_string();
    let compact_uuid = Uuid::new_v4().to_string();
    let post_user_uuid = Uuid::new_v4().to_string();
    let post_assistant_uuid = Uuid::new_v4().to_string();
    let cwd = ws.display().to_string();
    let rows = [
        json!({
            "type": "user",
            "uuid": pre_uuid,
            "parentUuid": Value::Null,
            "sessionId": session_id.to_string(),
            "agentProvider": "chatgpt",
            "cwd": cwd,
            "timestamp": "2026-12-29T10:00:00Z",
            "message": {"role": "user", "content": "before compaction"}
        }),
        json!({
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": compact_uuid,
            "parentUuid": pre_uuid,
            "sessionId": session_id.to_string(),
            "agentProvider": "chatgpt",
            "cwd": cwd,
            "timestamp": "2026-12-29T10:01:00Z",
            "message": {"role": "user", "content": "compacted context"}
        }),
        json!({
            "type": "user",
            "uuid": post_user_uuid,
            "parentUuid": compact_uuid,
            "sessionId": session_id.to_string(),
            "agentProvider": "chatgpt",
            "cwd": cwd,
            "timestamp": "2026-12-29T10:02:00Z",
            "message": {
                "id": "nested-fake-id",
                "uuid": "nested-fake-uuid",
                "role": "user",
                "content": "after compaction"
            }
        }),
        json!({
            "type": "assistant",
            "uuid": post_assistant_uuid,
            "parentUuid": post_user_uuid,
            "sessionId": session_id.to_string(),
            "agentProvider": "chatgpt",
            "cwd": cwd,
            "timestamp": "2026-12-29T10:03:00Z",
            "message": {"role": "assistant", "content": "post reply"}
        }),
    ];
    let mut body = String::new();
    for row in rows {
        body.push_str(&row.to_string());
        body.push('\n');
    }
    fs::write(store.join(format!("{session_id}.jsonl")), body).unwrap();

    let cancel = AtomicBool::new(false);
    let replay = replay_session(&store, &ws, session_id, HistoryScope::CurrentWorkspace, &cancel).unwrap();
    assert_eq!(replay.messages.len(), 3);
    assert_eq!(replay.messages[0]["role"], "system");
    assert_eq!(replay.messages[0]["content"], "compacted context");
    assert_eq!(replay.messages[0]["uuid"], compact_uuid);
    assert_eq!(replay.messages[0]["id"], compact_uuid);
    assert_eq!(replay.messages[1]["uuid"], post_user_uuid);
    assert_eq!(replay.messages[1]["id"], post_user_uuid);
    assert_eq!(replay.messages[2]["uuid"], post_assistant_uuid);
    assert_eq!(replay.messages[2]["id"], post_assistant_uuid);

    // Matches CLI latest_selectable_uuid selection order (rev find_map valid Uuid).
    let latest = replay
        .messages
        .iter()
        .rev()
        .find_map(|m| m["uuid"].as_str().filter(|u| Uuid::parse_str(u).is_ok()))
        .unwrap();
    assert_eq!(latest, post_assistant_uuid);
}
