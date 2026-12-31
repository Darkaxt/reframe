//! Moves through the real dispatch, with disposable repositories.
use super::*;
use std::time::Duration;

struct Console {
    allow: bool,
    foreground: bool,
    prompts: Vec<(String, Value)>,
    shown: String,
}
impl Console {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            foreground: true,
            prompts: vec![],
            shown: String::new(),
        }
    }
}
impl Ui for Console {
    // As in the host: a queued turn still reports an interactive transport.
    fn interviews_allowed(&self) -> bool {
        self.foreground
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        self.prompts.push((name.into(), input.clone()));
        self.allow
    }
    fn delta(&mut self, text: &str) -> Result<(), String> {
        self.shown = text.into();
        Ok(())
    }
}

fn git(root: &Path, args: &[&str]) {
    let cancel = AtomicBool::new(false);
    let out = process::worktree::run_git(root, args, true, Duration::from_secs(30), &cancel, 1 << 20).unwrap();
    assert!(out.success(), "git {args:?}: {}", out.stderr_lossy());
}

struct Fixture {
    _store: crate::worktree::TestStore,
    temp: tempfile::TempDir,
    root: PathBuf,
    path: PathBuf,
}
fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-b", "main"]);
    git(&root, &["config", "user.name", "Test"]);
    git(&root, &["config", "user.email", "test@example.com"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    git(&root, &["config", "core.eol", "lf"]);
    fs::write(root.join("a.txt"), "original\n").unwrap();
    fs::write(root.join("CLAUDE.md"), "guidance from the original").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "init"]);
    let path = temp.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let store = crate::worktree::set_test_store(temp.path().join("worktree-store"));
    Fixture {
        _store: store,
        temp,
        root,
        path,
    }
}
impl Fixture {
    fn session(&self, resume: bool) -> Session {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        let mut session = Session::open(&self.root, &self.path, resume, provider, Arc::default()).unwrap();
        session.configured = true;
        session
    }
}
fn enter(session: &mut Session, name: &str, ui: &mut Console) -> PathBuf {
    session
        .call("EnterWorktree", &json!({"name":name}), "enter", ui, false)
        .unwrap();
    session.root.clone()
}
fn batch(calls: &[(&str, Value)]) -> Value {
    let blocks: Vec<_> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, input))| json!({"type":"tool_use","id":i.to_string(),"name":name,"input":input}))
        .collect();
    json!({"role":"assistant","content":blocks})
}

#[test]
fn a_move_switches_reads_guidance_and_hook_directory_together() {
    let f = fixture();
    let mut s = f.session(false);
    let hooks = json!({"hooks":{"PostToolUse":[{"matcher":"ExitWorktree|Read|EnterWorktree","hooks":[{"type":"command","command":"cat > hook.json"}]}]}});
    s.extensions = process::Extensions::open(&f.root, &hooks, &s.cancel).unwrap();
    let mut ui = Console::new(true);
    s.call("Read", &json!({"file_path":"a.txt"}), "r", &mut ui, false)
        .unwrap();
    ui.prompts.clear();
    let tree = enter(&mut s, "one", &mut ui);
    // One prepared prompt, not the ordinary one on top of it.
    assert_eq!(ui.prompts.len(), 1);
    assert_eq!(ui.prompts[0].1["name"], "one");
    assert_ne!(tree, f.root);
    let observed: Value = serde_json::from_slice(&fs::read(tree.join("hook.json")).unwrap()).unwrap();
    assert_eq!(observed["cwd"], json!(tree));
    assert!(s.worktree_guidance().contains(tree.to_str().unwrap()));

    // The read of the identical original file gives no right to edit this copy.
    let edit = json!({"file_path":"a.txt","old_string":"original","new_string":"changed"});
    assert!(s.call("Edit", &edit, "e", &mut ui, false).is_err());
    s.call("Read", &json!({"file_path":"a.txt"}), "r", &mut ui, false)
        .unwrap();
    s.call("Edit", &edit, "e", &mut ui, false).unwrap();
    assert_eq!(fs::read_to_string(tree.join("a.txt")).unwrap(), "changed\n");
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "original\n");

    ui.prompts.clear();
    s.call("ExitWorktree", &json!({"action":"keep"}), "x", &mut ui, false)
        .unwrap();
    assert_eq!(ui.prompts.len(), 1);
    assert_eq!(ui.prompts[0].1["worktreePath"], json!(tree));
    assert_eq!(s.root, f.root);
    assert_eq!(s.worktree_guidance(), "");
}

#[test]
fn a_failed_switch_leaves_the_previous_workspace_in_effect() {
    let f = fixture();
    let mut s = f.session(false);
    let hooks = json!({"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"cat > hook.json"}]}]}});
    s.extensions = process::Extensions::open(&f.root, &hooks, &s.cancel).unwrap();
    let mut ui = Console::new(true);
    s.call("Read", &json!({"file_path":"a.txt"}), "r", &mut ui, false)
        .unwrap();
    let bad = f.temp.path().join("bad");
    fs::create_dir(&bad).unwrap();
    fs::write(bad.join("CLAUDE.md"), [0xff, 0xfe, 0x00, 0xd8]).unwrap();
    let system = s.system.clone();
    assert!(s.rebind_workspace(bad, &mut ui).is_err());
    assert!(s.rebind_workspace(f.temp.path().join("missing"), &mut ui).is_err());
    assert_eq!(s.root, f.root);
    assert_eq!(s.system, system);
    fs::remove_file(f.root.join("hook.json")).unwrap();
    let edit = json!({"file_path":"a.txt","old_string":"original","new_string":"changed"});
    s.call("Edit", &edit, "e", &mut ui, false).unwrap();
    assert!(f.root.join("hook.json").is_file());
}

#[test]
fn calls_after_a_worktree_call_never_run_in_either_directory() {
    let f = fixture();
    let mut s = f.session(false);
    let tools: Vec<_> = files::schemas(true).into_iter().chain(schemas()).collect();
    let write = ("Write", json!({"file_path":"pending.txt","content":"x"}));
    let requests = [
        // Refused by the user, not loaded, and accepted.
        (false, tools.clone()),
        (true, files::schemas(true)),
        (true, tools),
    ];
    for (allow, tools) in requests {
        let answer = batch(&[("EnterWorktree", json!({"name":"one"})), write.clone()]);
        let results = s.results(&answer, &tools, &mut Console::new(allow), false).unwrap();
        let second = &results["content"][1];
        assert_eq!(second["is_error"], true);
        assert!(second["content"].as_str().unwrap().starts_with("Not run"));
        assert!(!f.root.join("pending.txt").exists());
        assert!(!s.root.join("pending.txt").exists());
    }
    assert_ne!(s.root, f.root);
}

#[test]
fn discovery_never_replaces_a_trusted_foreground_request() {
    let f = fixture();
    let mut s = f.session(false);
    let listed = |s: &mut Session, interviews| {
        s.inventory(&[], true, interviews).unwrap();
        s.discover(&json!({"query":"select:EnterWorktree,ExitWorktree"}), true)
            .unwrap()
    };
    let mut queued = Console::new(true);
    queued.foreground = false;
    assert!(listed(&mut s, false).contains("ExitWorktree"));
    let request = json!({"name":"one"});
    let refusal = s.call("EnterWorktree", &request, "q", &mut queued, false).unwrap_err();
    assert!(refusal.contains("send the request again"), "{refusal}");
    let mut ui = Console::new(true);
    assert!(s.call("EnterWorktree", &request, "c", &mut ui, true).is_err());

    s.history.plan.transition(true);
    assert!(s.worktree_schemas().is_empty());
    assert!(s.call("EnterWorktree", &request, "p", &mut ui, false).is_err());
    s.history.plan.transition(false);
    s.policy = permissions::Policy::parse(&json!({"permissions":{"deny":["EnterWorktree"]}})).unwrap();
    assert!(!listed(&mut s, true).contains("\"EnterWorktree\""));
    assert!(s.call("EnterWorktree", &request, "d", &mut ui, false).is_err());
    s.policy = Default::default();
    s.plugins.bare = true;
    assert!(s.worktree_schemas().is_empty());
    assert!(s.call("EnterWorktree", &request, "b", &mut ui, false).is_err());
    s.plugins.bare = false;
    assert!(queued.prompts.is_empty() && ui.prompts.is_empty());
    assert!(!f.root.join(".openclaude").exists());
    // The same request, sent again in the foreground, reaches the exact approval.
    enter(&mut s, "one", &mut ui);
    assert_eq!(ui.prompts[0].1["name"], "one");
}

#[test]
fn schemas_stay_strict_for_each_provider() {
    let names = |v: &Value| v["required"].as_array().map_or(0, Vec::len);
    let [enter, exit] = schemas();
    assert_eq!(enter["input_schema"]["additionalProperties"], false);
    assert_eq!(names(&enter["input_schema"]), 0);
    assert_eq!(exit["input_schema"]["required"], json!(["action"]));
    let strict = codex_schema::tools(&schemas());
    assert_eq!(
        strict[0]["parameters"]["properties"]["name"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(names(&strict[1]["parameters"]), 2);
}

#[test]
fn a_running_command_blocks_removal_and_the_checkout_stays_reserved_between_turns() {
    let f = fixture();
    let mut life = Lifecycle::new(false);
    let mut s = f.session(false);
    life.start(&mut s).unwrap();
    let mut ui = Console::new(true);
    let tree = enter(&mut s, "one", &mut ui);
    let sleep = json!({"command":"sleep 60","run_in_background":true});
    s.call("Bash", &sleep, "job", &mut ui, false).unwrap();
    let job = s.jobs.running_in(&tree).pop().unwrap();
    assert!(s.jobs.running_in(&f.root.join("elsewhere")).is_empty());
    ui.prompts.clear();
    let remove = json!({"action":"remove"});
    let refused = s.call("ExitWorktree", &remove, "x", &mut ui, false).unwrap_err();
    assert!(refused.contains(&job), "{refused}");
    assert!(ui.prompts.is_empty());
    life.retain_workspace(&s);
    drop(s);
    // The exit preview resumes without settings or `start`, and must still count the command.
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let s = life.resume_turn(&f.root, &f.path, provider, Arc::default()).unwrap();
    let summary = s.worktree_exit_summary();
    assert_eq!(summary["backgroundCommands"], 1, "{summary}");
    assert_eq!(summary["canRemove"], false);
    s.jobs.control(&format!("stop {job}")).unwrap();

    let lease = Arc::downgrade(&s.worktree_lease().unwrap());
    life.retain_workspace(&s);
    drop(s);
    assert!(lease.upgrade().is_some());
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut s = life.resume_turn(&f.root, &f.path, provider, Arc::default()).unwrap();
    assert_eq!(s.checked_editor_root().unwrap(), tree);
    s.configured = true;
    life.start(&mut s).unwrap();
    assert_eq!(s.root, tree);
    s.call("ExitWorktree", &remove, "x", &mut ui, false).unwrap();
    assert!(!tree.exists());
    drop(s);
    assert!(lease.upgrade().is_none());
    life.finish("other").unwrap();
}

#[test]
fn the_local_control_uses_the_same_approval_and_tells_the_model() {
    let f = fixture();
    let mut s = f.session(false);
    let mut no = Console::new(false);
    assert!(s.worktree_command(" enter one", &mut no).is_err());
    assert_eq!(no.prompts[0].0, "EnterWorktree");
    assert!(s.history.messages.is_empty());
    let mut ui = Console::new(true);
    s.worktree_command("", &mut ui).unwrap();
    assert!(ui.shown.contains("No active worktree"));
    s.worktree_command("enter one", &mut ui).unwrap();
    assert!(ui.shown.contains("now working in the worktree"), "{}", ui.shown);
    assert_eq!(s.history.messages.len(), 1);
    assert!(s.history.messages[0].to_string().contains("Not a request to act"));
    assert!(s.worktree_command("remove --force", &mut ui).is_err());
    s.worktree_command("keep", &mut ui).unwrap();
    s.worktree_command("status", &mut ui).unwrap();
    assert!(ui.shown.contains("Kept: one"), "{}", ui.shown);
    drop(s);
    assert_eq!(f.session(true).history.messages.len(), 2);
}

#[test]
fn status_text_shows_the_original_branch_and_a_changed_directory() {
    let f = fixture();
    fs::create_dir(f.root.join("sub")).unwrap();
    fs::write(f.root.join("sub/b.txt"), "b").unwrap();
    git(&f.root, &["add", "."]);
    git(&f.root, &["commit", "-m", "sub"]);
    let mut s = f.session(false);
    let mut ui = Console::new(true);
    // Everything below the model line.
    let status = |s: &mut Session, ui: &mut Console| {
        s.turn("/status", ui).unwrap();
        ui.shown.lines().skip(1).map(str::to_owned).collect::<Vec<_>>()
    };
    let current = |path: &Path| format!("Current directory: {}", path.display());
    assert!(status(&mut s, &mut ui).is_empty(), "{}", ui.shown);

    s.workspace_command("/cd sub", &mut ui).unwrap().unwrap();
    assert_eq!(status(&mut s, &mut ui), [current(&f.root.join("sub"))]);
    s.workspace_command("/cd ..", &mut ui).unwrap().unwrap();
    assert!(status(&mut s, &mut ui).is_empty(), "{}", ui.shown);

    let tree = enter(&mut s, "one", &mut ui);
    let active = format!(
        "Worktree: one · {} · branch: worktree-one · original directory: {} · original branch: main",
        tree.display(),
        f.root.display()
    );
    // A separate row with options for manual Git may follow, depending on the repository.
    let rows = status(&mut s, &mut ui);
    assert_eq!(rows[0], active);
    assert!(!rows.iter().any(|r| r.starts_with("Current directory:")), "{rows:?}");
    s.workspace_command("/cd sub", &mut ui).unwrap().unwrap();
    let rows = status(&mut s, &mut ui);
    assert_eq!(rows[..2], [active, current(&tree.join("sub"))]);

    // A detached HEAD has no branch to name.
    s.worktree_command("keep", &mut ui).unwrap();
    git(&f.root, &["checkout", "--detach"]);
    enter(&mut s, "two", &mut ui);
    let text = status(&mut s, &mut ui).join("\n");
    assert!(
        text.starts_with("Worktree: two") && !text.contains("original branch"),
        "{text}"
    );
}

#[test]
fn hooks_keep_the_project_variable_while_their_directory_moves() {
    let f = fixture();
    let mut s = f.session(false);
    let hooks = json!({"hooks":{"PostToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"printf %s \"$CLAUDE_PROJECT_DIR\" > project.txt"}]}]}});
    s.extensions = process::Extensions::open_at(s.workspace(&f.root).unwrap(), &hooks, &s.cancel).unwrap();
    let mut ui = Console::new(true);
    let read = json!({"file_path":"a.txt"});
    s.call("Read", &read, "r", &mut ui, false).unwrap();
    let before = fs::read_to_string(f.root.join("project.txt")).unwrap();
    let tree = enter(&mut s, "one", &mut ui);
    s.call("Read", &read, "r", &mut ui, false).unwrap();
    assert!(before.starts_with('/') && before.ends_with("/workspace"));
    assert_eq!(fs::read_to_string(tree.join("project.txt")).unwrap(), before);
}

#[test]
fn a_directory_change_is_local_foreground_and_recorded_once() {
    let f = fixture();
    let sub = f.root.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("CLAUDE.md"), "guidance from the subdirectory").unwrap();
    let mut s = f.session(false);
    let mut ui = Console::new(true);
    let count = s.history.messages.len();
    s.workspace_command("/cd", &mut ui).unwrap().unwrap();
    assert!(ui.shown.contains(f.root.to_str().unwrap()));
    ui.foreground = false;
    assert!(s.workspace_command("/cd sub", &mut ui).unwrap().is_err());
    assert_eq!((&s.root, s.history.messages.len()), (&f.root, count));

    ui.foreground = true;
    s.workspace_command("/cd \"sub\"", &mut ui).unwrap().unwrap();
    assert_eq!(s.root.canonicalize().unwrap(), sub.canonicalize().unwrap());
    assert_eq!(s.history.messages.len(), count + 1);
    assert!(s.system.contains("guidance from the original"));
    assert!(s.system.contains("guidance from the subdirectory"));
    assert!(s.workspace_command("/cdx", &mut ui).is_none());
    assert!(schemas().iter().all(|tool| tool["name"] != "cd"));
}

#[test]
fn file_tools_reach_the_allowed_parent_after_cd_but_not_beyond_it() {
    let f = fixture();
    fs::create_dir(f.root.join("sub")).unwrap();
    fs::write(f.temp.path().join("outside.txt"), "outside").unwrap();
    let mut s = f.session(false);
    let hooks =
        json!({"hooks":{"PreToolUse":[{"matcher":"Edit","hooks":[{"type":"command","command":"cat > hook.json"}]}]}});
    s.extensions = process::Extensions::open_at(s.workspace(&f.root).unwrap(), &hooks, &s.cancel).unwrap();
    let mut ui = Console::new(true);
    s.call("Read", &json!({"file_path":"a.txt"}), "r", &mut ui, false)
        .unwrap();
    s.workspace_command("/cd sub", &mut ui).unwrap().unwrap();
    // Reads from before the move give no right to edit.
    let edit = json!({"file_path":"../a.txt","old_string":"original","new_string":"changed"});
    assert!(s.call("Edit", &edit, "e", &mut ui, false).is_err());
    s.call("Read", &json!({"file_path":"../a.txt"}), "r", &mut ui, false)
        .unwrap();
    s.call("Edit", &edit, "e", &mut ui, false).unwrap();
    assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "changed\n");
    let hook: Value = serde_json::from_slice(&fs::read(f.root.join("sub/hook.json")).unwrap()).unwrap();
    let seen = Path::new(hook["tool_input"]["file_path"].as_str().unwrap());
    assert!(seen.is_absolute());
    assert_eq!(
        seen.canonicalize().unwrap(),
        f.root.join("a.txt").canonicalize().unwrap()
    );
    for path in [PathBuf::from("../../outside.txt"), f.temp.path().join("outside.txt")] {
        assert!(s.call("Read", &json!({"file_path":path}), "o", &mut ui, false).is_err());
    }
}

#[test]
fn local_guidance_follows_into_a_worktree_once() {
    let f = fixture();
    fs::write(f.root.join("CLAUDE.local.md"), "local rule").unwrap();
    let mut s = f.session(false);
    let mut ui = Console::new(true);
    let tree = enter(&mut s, "one", &mut ui);
    let count = |s: &Session, text: &str| s.system.matches(text).count();
    assert_eq!(count(&s, "local rule"), 1);
    assert_eq!(count(&s, "guidance from the original"), 1);
    fs::write(tree.join("CLAUDE.local.md"), "own rule").unwrap();
    let text = s.local_context(&tree, true).unwrap();
    assert!(text.contains("own rule") && !text.contains("local rule"));
}

#[test]
fn an_exit_preview_knows_the_remove_hook_only_from_an_approved_configuration() {
    let f = fixture();
    let made = f.temp.path().join("made");
    let shell = made.display().to_string().replace('\\', "/");
    let config = json!({"hooks":{
        "WorktreeCreate":[{"hooks":[{"type":"command","command":format!("cat > /dev/null; mkdir '{shell}' && printf '%s' '{shell}'")}]}],
        "WorktreeRemove":[{"hooks":[{"type":"command","command":"cat > removed.json"}]}]
    }});
    let mut life = Lifecycle::new(false);
    let mut s = f.session(false);
    s.extensions = process::Extensions::open(&f.root, &config, &s.cancel).unwrap();
    life.start(&mut s).unwrap();
    enter(&mut s, "one", &mut Console::new(true));
    life.retain_workspace(&s);
    drop(s);
    let resume = |life: &mut Lifecycle| {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        life.resume_turn(&f.root, &f.path, provider, Arc::default()).unwrap()
    };
    let s = resume(&mut life);
    let summary = s.worktree_exit_summary();
    assert_eq!(summary["canRemove"], true, "{summary}");
    // Knowing about the hook gives no right or means to run it.
    assert!(!s.configured && !s.extensions.has_worktree_remove());
    drop(s);
    drop(life);

    let mut cold = Lifecycle::new(true);
    let s = resume(&mut cold);
    let summary = s.worktree_exit_summary();
    assert_eq!(summary["canRemove"], false);
    let reason = summary["reason"].as_str().unwrap();
    assert!(reason.contains("/worktree remove --discard"), "{reason}");
    assert!(made.is_dir() && !f.root.join("removed.json").exists() && !made.join("removed.json").exists());
}

#[test]
fn a_failed_input_keeps_the_restored_checkout_reserved() {
    struct Disconnected;
    impl Ui for Disconnected {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("setup must not start")
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn status(&mut self, _: Value) -> Result<(), String> {
            Err("client gone".into())
        }
    }

    for broken_guidance in [false, true] {
        let f = fixture();
        let mut s = f.session(false);
        let tree = enter(&mut s, "reserved", &mut Console::new(true));
        let lease = s.worktree_lease().unwrap();
        let observe = Arc::downgrade(&lease);
        drop(s);
        let guidance = tree.join("CLAUDE.md");
        if broken_guidance {
            fs::write(&guidance, "a".repeat(2 * 1024 * 1024)).unwrap();
        }
        let mut life = Lifecycle::new(true);
        let provider = || Provider::new("chatgpt", "codexplan", None).unwrap();
        let result = life.open_input(
            TurnInput {
                prompt: "/status",
                root: &f.root,
                path: &f.path,
                provider: provider(),
                cancel: Arc::default(),
                config: None,
            },
            &mut Disconnected,
        );
        let error = result.err().expect("input must fail");
        if broken_guidance {
            assert_ne!(error, "client gone", "guidance must fail before status");
            fs::write(&guidance, "guidance from the original").unwrap();
        } else {
            assert_eq!(error, "client gone");
        }
        drop(lease);
        assert!(observe.upgrade().is_some(), "input failure released the checkout");
        let restored = life.resume_turn(&f.root, &f.path, provider(), Arc::default()).unwrap();
        assert_eq!(restored.root, tree);
        drop(restored);
        drop(life);
        assert!(observe.upgrade().is_none());
    }
}

#[test]
fn an_editor_gets_the_verified_root_and_attachments_start_in_the_current_directory() {
    let f = fixture();
    fs::create_dir(f.root.join("sub")).unwrap();
    fs::write(f.root.join("sub/b.txt"), "b").unwrap();
    git(&f.root, &["add", "."]);
    git(&f.root, &["commit", "-m", "sub"]);
    fs::write(f.root.join("dot.gif"), b"GIF89a\x01\0\x01\0\0\0\0;").unwrap();
    let mut s = f.session(false);
    let mut ui = Console::new(true);
    s.workspace_command("/cd sub", &mut ui).unwrap().unwrap();
    assert_eq!(s.checked_editor_root().unwrap(), f.root);
    let (cwd, boundary) = s.attachment_context();
    assert_eq!((&cwd, &boundary), (&s.root, &f.root));
    let attach = |path: &str| Attachments::from_paths_at(&cwd, &boundary, &[path.into()]);
    assert!(attach("../dot.gif").is_ok());
    assert!(attach("dot.gif").is_err());
    assert!(attach("../../dot.gif").is_err());

    s.workspace_command("/cd ..", &mut ui).unwrap().unwrap();
    let tree = enter(&mut s, "one", &mut ui);
    s.workspace_command("/cd sub", &mut ui).unwrap().unwrap();
    ui.prompts.clear();
    assert_eq!(s.checked_editor_root().unwrap(), tree);
    assert_eq!(s.attachment_context(), (tree.join("sub"), tree.clone()));
    assert!(ui.prompts.is_empty());

    // Replaced by another directory: refused, not answered with the launch directory.
    fs::rename(&tree, tree.with_file_name("moved")).unwrap();
    fs::create_dir_all(tree.join("sub")).unwrap();
    assert!(s.checked_editor_root().is_err());
}
