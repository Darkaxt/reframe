//! Focused Windows integration test for T20 managed Git shell dispatch.
//! Proves that ordinary shell Git invoked through the shared `Session::call`
//! dispatch receives scoped `core.longpaths` and `core.hooksPath` across enter,
//! reopen, Keep, named reuse and opt-out without mutating main or sibling
//! checkouts.
use super::*;

struct ExactBashApprove<'a> {
    expected: &'a str,
    approved: bool,
}

impl Ui for ExactBashApprove<'_> {
    fn interactive(&self) -> bool {
        true
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        let ok = name == "Bash" && input["command"].as_str() == Some(self.expected);
        assert!(ok, "unexpected approval request: {name} {input}");
        self.approved = true;
        true
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn shell_git(session: &mut Session, command: &str, id: &str) -> String {
    let mut ui = ExactBashApprove {
        expected: command,
        approved: false,
    };
    let result = session
        .call("Bash", &json!({ "command": command }), id, &mut ui, false)
        .unwrap_or_else(|e| panic!("Bash `{command}` failed: {e}"));
    assert!(ui.approved, "expected synthetic approval for `{command}`");
    result.as_str().unwrap_or_default().to_owned()
}

fn has_command_scope_longpaths_true(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.split_whitespace().collect::<Vec<_>>() == ["command", "true"])
}

fn has_command_scope_husky_hooks(output: &str) -> bool {
    output.lines().any(|line| {
        let mut parts = line.splitn(2, char::is_whitespace);
        matches!(
            (parts.next(), parts.next().map(str::trim)),
            (Some("command"), Some(val)) if val.ends_with(".husky")
        )
    })
}

fn marker_lines(marker: &Path) -> Vec<String> {
    match fs::read_to_string(marker) {
        Ok(text) => text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("read marker {}: {e}", marker.display()),
    }
}

fn git_local_unset(root: &Path, key: &str) {
    let out = process::worktree::run_git(
        root,
        &["config", "--local", "--get", key],
        true,
        Duration::from_secs(30),
        &AtomicBool::new(false),
        1024 * 1024,
    )
    .unwrap();
    assert_eq!(
        out.code,
        1,
        "expected exit code 1 (unset) for local `{key}` in {}, got code {} stdout={} stderr={}",
        root.display(),
        out.code,
        out.stdout_lossy(),
        out.stderr_lossy()
    );
    assert!(
        out.stdout_lossy().trim().is_empty() && out.stderr_lossy().trim().is_empty(),
        "expected empty output for unset local `{key}` in {}, got stdout={} stderr={}",
        root.display(),
        out.stdout_lossy(),
        out.stderr_lossy()
    );
}

#[test]
fn managed_shell_git_reaches_long_path_edit_and_marker_hook_across_lifecycle() {
    let fixture = Fixture::new(true);
    let marker = fixture.root.parent().unwrap().join("t20-hook-marker.txt");
    let husky = fixture.root.join(".husky");
    fs::create_dir(&husky).unwrap();
    let hook = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$(git rev-parse --show-toplevel)\" >> '{}'\n",
        posix_path(&marker)
    );
    fs::write(husky.join("post-commit"), hook).unwrap();

    // Create a sibling worktree outside the session to verify it stays untouched.
    let sibling = fixture.root.parent().unwrap().join("sibling-wt");
    let sibling_arg = sibling.to_string_lossy().into_owned();
    git(&fixture.root, &["worktree", "add", "-b", "sibling", &sibling_arg]);

    // Relative path > 220 chars so combined checkout path exceeds Windows MAX_PATH (260).
    let long_dir = [
        "segment_alpha_0123456789_0123456789_0123456789",
        "segment_beta__0123456789_0123456789_0123456789",
        "segment_gamma_0123456789_0123456789_0123456789",
        "segment_delta_0123456789_0123456789_0123456789",
        "segment_epsil_0123456789_0123456789_0123456789",
    ]
    .join("/");
    let long_file = format!("{long_dir}/deep_note.txt");

    let mut session = fixture.session(false);
    let mut ui = Prompt::new(true);

    // 1. Enter worktree and verify ordinary shell Git receives scoped config.
    let entered = call(&mut session, "EnterWorktree", json!({"name": "a"}), &mut ui).unwrap();
    let path = checkout(&entered);
    let expected_toplevel = git(&path, &["rev-parse", "--show-toplevel"]);
    assert!(
        path.join(&long_file).as_os_str().len() > 260,
        "expected full path to exceed Windows MAX_PATH"
    );

    let cfg_enter = shell_git(
        &mut session,
        "git config --show-scope --get core.longpaths && git config --show-scope --get core.hooksPath",
        "t20-enter-cfg",
    );
    assert!(has_command_scope_longpaths_true(&cfg_enter), "{cfg_enter}");
    assert!(has_command_scope_husky_hooks(&cfg_enter), "{cfg_enter}");

    shell_git(
        &mut session,
        &format!(
            "mkdir -p '{long_dir}' && printf 'enter\\n' > '{long_file}' && git add '{long_file}' && git commit -m 'enter long path'"
        ),
        "t20-enter-commit",
    );
    assert_eq!(marker_lines(&marker), vec![expected_toplevel.clone()]);

    // Main and sibling checkouts must keep shared/local config clean and not fire the hook.
    for untouched in [&fixture.root, &sibling] {
        git_local_unset(untouched, "core.hooksPath");
        git_local_unset(untouched, "core.longpaths");
    }
    fs::write(sibling.join("sibling.txt"), "sibling\n").unwrap();
    git(&sibling, &["add", "sibling.txt"]);
    git(&sibling, &["commit", "-m", "sibling commit"]);
    assert_eq!(
        marker_lines(&marker),
        vec![expected_toplevel.clone()],
        "sibling commit must not fire scoped hook"
    );

    // 2. Reopen session and verify scoped config still reaches ordinary shell Git.
    drop(session);
    let mut session = fixture.session(true);
    let cfg_reopen = shell_git(
        &mut session,
        "git config --show-scope --get core.longpaths && git config --show-scope --get core.hooksPath",
        "t20-reopen-cfg",
    );
    assert!(has_command_scope_longpaths_true(&cfg_reopen), "{cfg_reopen}");
    assert!(has_command_scope_husky_hooks(&cfg_reopen), "{cfg_reopen}");

    shell_git(
        &mut session,
        &format!("printf 'reopen\\n' > '{long_file}' && git add '{long_file}' && git commit -m 'reopen long path'"),
        "t20-reopen-commit",
    );
    assert_eq!(marker_lines(&marker), vec![expected_toplevel.clone(); 2]);

    // 3. Keep worktree: return to main, scoped config stops applying to main shell Git.
    let kept = call(&mut session, "ExitWorktree", json!({"action": "keep"}), &mut ui).unwrap();
    assert_eq!(session.root, fixture.root);
    assert!(session.active_scoped_git().unwrap().is_none());
    assert!(kept["message"].as_str().unwrap().contains("core.hooksPath"));

    shell_git(
        &mut session,
        "printf 'main-after-keep\\n' > main_note.txt && git add main_note.txt && git commit -m 'main after keep'",
        "t20-main-after-keep",
    );
    assert_eq!(
        marker_lines(&marker),
        vec![expected_toplevel.clone(); 2],
        "main commit after Keep must not fire scoped hook"
    );

    // 4. Named reuse from a separate chat restores scoped config for ordinary shell Git.
    let other = fixture.other();
    let mut reused = other.session(false);
    let reentered = call(&mut reused, "EnterWorktree", json!({"name": "a"}), &mut ui).unwrap();
    assert_eq!(checkout(&reentered), path);

    let cfg_reuse = shell_git(
        &mut reused,
        "git config --show-scope --get core.longpaths && git config --show-scope --get core.hooksPath",
        "t20-reuse-cfg",
    );
    assert!(has_command_scope_longpaths_true(&cfg_reuse), "{cfg_reuse}");
    assert!(has_command_scope_husky_hooks(&cfg_reuse), "{cfg_reuse}");

    shell_git(
        &mut reused,
        &format!("printf 'reuse\\n' > '{long_file}' && git add '{long_file}' && git commit -m 'reuse long path'"),
        "t20-reuse-commit",
    );
    assert_eq!(marker_lines(&marker), vec![expected_toplevel.clone(); 3]);

    // 5. Opt-out stops injecting core.longpaths while preserving scoped hooksPath.
    reused.worktree_settings = json!({"autoConfigureLongPaths": false});
    let cfg_opt_out = shell_git(
        &mut reused,
        "git config --show-scope --get core.longpaths || true; git config --show-scope --get core.hooksPath",
        "t20-opt-out-cfg",
    );
    assert!(
        !has_command_scope_longpaths_true(&cfg_opt_out),
        "opt-out must stop injecting core.longpaths: {cfg_opt_out}"
    );
    assert!(has_command_scope_husky_hooks(&cfg_opt_out), "{cfg_opt_out}");
}
