//! End-to-end local language controls against the same synthetic peer as the protocol tests.
use super::*;
use crate::{Lifecycle, Provider};
use std::{fs, path::Path, sync::atomic::Ordering};

#[derive(Default)]
struct Local {
    allow: bool,
    text: String,
    actions: Vec<String>,
    reply: Value,
    notices: Arc<Mutex<Vec<String>>>,
}
impl Ui for Local {
    fn language_notice(&self) -> Notice {
        let notices = self.notices.clone();
        Arc::new(move |text| notices.lock().unwrap().push(text))
    }
    fn status(&mut self, status: Value) -> Result<()> {
        if status["kind"] == "lsp_notice" {
            self.language_notice()(status["text"].as_str().unwrap().to_owned());
        }
        Ok(())
    }
    fn delta(&mut self, text: &str) -> Result<()> {
        self.text = text.into();
        Ok(())
    }
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        self.actions.push(name.into());
        if name == "LSP" {
            assert_eq!(input["launch"]["source"], "orbit@unit");
            assert_eq!(input["launch"]["transport"], "stdio");
        }
        self.allow
    }
    fn lsp_setup(&mut self, view: Value) -> Result<Value> {
        self.actions.push(view["kind"].as_str().unwrap().into());
        Ok(self.reply.clone())
    }
}
fn write(path: &Path, v: Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, v.to_string()).unwrap();
}
fn fixture(base: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let home = base.join("user");
    let work = base.join("project");
    let market = base.join("catalog");
    for dir in [&work, &market.join("orbit"), &market.join("base")] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(work.join("source.rs"), "fn test() {}\n😀Orbit()\n").unwrap();
    let exe = crate::process::resolve(&work, "python.exe").unwrap();
    let peer = super::tests::peer_script();
    let trace = base.join("trace.jsonl");
    let decl = json!({"command":document::plain(&exe).unwrap(),"args":["-I","-B",peer,trace],"extensionToLanguage":{".rs":"rust"}});
    write(
        &market.join(".claude-plugin/marketplace.json"),
        json!({"name":"unit","plugins":[
        {"name":"orbit","source":"./orbit","dependencies":["base"],"description":"Fixture language support","lspServers":{"unit":decl}},
        {"name":"base","source":"./base"}]}),
    );
    write(
        &home.join("plugins/known_marketplaces.json"),
        json!({"unit":{"source":{"source":"directory","path":market},"installLocation":market}}),
    );
    (home, work, trace)
}
fn provider() -> Provider {
    Provider::new("chatgpt", "codexplan", None).unwrap()
}
fn configure(s: &mut Session, home: &Path, ui: &mut Local) {
    let snap = settings::Snapshot::load(&s.root, home, None).unwrap();
    s.plugins.settings_origin = Some((home.to_owned(), None, snap.config.clone()));
    s.apply_snapshot(snap, ui).unwrap();
}
fn query(s: &mut Session, ui: &mut Local, file: &str) -> Result<Value> {
    s.call(
        "LSP",
        &json!({"operation":"hover","filePath":file,"line":2,"character":3}),
        "fixture",
        ui,
        false,
    )
}
fn trace(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
#[test]
fn large_results_require_consent_and_the_original_session() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, _) = fixture(base.path());
    let mut ui = Local::default();
    let open = |ui: &mut Local| {
        let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
        configure(&mut s, &home, ui);
        s
    };
    let mut s = open(&mut ui);
    let small = json!("a".repeat(50000));
    assert_eq!(results::retain(&s, small.clone()).unwrap(), small);
    let projected = s.language_hook(
        &json!({"tool_name":"LSP"}),
        &json!({"operation":"hover","result":"\"".repeat(70000),"resultCount":1}),
    );
    assert_eq!(projected["previewOnly"], true);
    assert!(projected.to_string().len() < crate::process::INPUT);
    assert_eq!(projected["resultCount"], 1);
    let blocked = base.path().join("tool-results");
    fs::write(&blocked, "not a directory").unwrap();
    let error = results::retain(&s, json!("a".repeat(50001))).unwrap_err();
    assert!(!error.contains("lsp-result:"));
    fs::remove_file(blocked).unwrap();
    let saved = results::retain(&s, json!(format!("{}LateSymbol", "λ".repeat(50001)))).unwrap();
    let text = saved.as_str().unwrap();
    assert!(!text.contains("LateSymbol"));
    assert_eq!(text.matches('λ').count(), 1000);
    let reference = text
        .split_once("file_path=")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let page = json!({"file_path":reference,"offset":7});
    assert!(s.call("Read", &page, "deny", &mut ui, false).is_err());
    ui.allow = true;
    let result = s.call("Read", &page, "page", &mut ui, false).unwrap();
    assert!(result.as_str().unwrap().contains("LateSymbol"));
    assert!(open(&mut ui).call("Read", &page, "other", &mut ui, false).is_err());
    write(&home.join("settings.json"), json!({"permissions":{"deny":["LSP"]}}));
    assert!(s.call("Read", &page, "changed", &mut ui, false).is_err());
}

#[test]
fn scoped_plugins_are_replaced_wholesale_except_managed_locks() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, _) = fixture(base.path());
    let installed = base.path().join("installed");
    let inline = base.path().join("inline");
    let exe = crate::process::system_exe("System32/where.exe").unwrap();
    for (root, extension) in [(&installed, ".one"), (&inline, ".two")] {
        write(
            &root.join(".claude-plugin/plugin.json"),
            json!({"name":"orbit","lspServers":["./missing.json",{"bad":{"command":""},"test":{"command":document::plain(&exe).unwrap(),"extensionToLanguage":{(extension):"fixture"}}},{"test":{"command":""}}]}),
        );
    }
    write(
        &home.join("plugins/installed_plugins.json"),
        json!({"version":2,"plugins":{"orbit@unit":[{"scope":"project","projectPath":work,"installPath":installed}]}}),
    );
    write(
        &work.join(".openclaude/settings.json"),
        json!({"enabledPlugins":{"orbit@unit":true},"pluginDirs":[inline]}),
    );
    let mut start = Startup::default();
    let inspect = |start: &Startup| {
        let cat = Catalog::load(&home, &work, start).unwrap();
        let (specs, errors) = config::collect(&work, &crate::process::root_path(&work).unwrap(), &cat);
        assert_eq!(specs.len(), 1, "{errors:?}");
        assert!(errors.len() >= 2);
        specs[0].languages.clone()
    };
    assert_eq!(inspect(&start)[0].0, ".one");
    start.dirs.push(inline);
    assert_eq!(inspect(&start)[0].0, ".two");
    start.trusted = json!({"managedPlugins":{"orbit@unit":true}});
    assert_eq!(inspect(&start)[0].0, ".one");
    start.trusted = json!({"managedPlugins":{"orbit@unit":false}});
    assert!(Catalog::load(&home, &work, &start).unwrap().plugins.is_empty());
    assert!(Catalog::load(&home, base.path(), &Startup::default())
        .unwrap()
        .plugins
        .is_empty());
}

#[test]
fn local_install_to_two_turns_fresh_consent_and_external_removal() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, log) = fixture(base.path());
    let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut lifecycle = Lifecycle::new(false);
    let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
    let mut ui = Local::default();
    configure(&mut s, &home, &mut ui);
    lifecycle.start(&mut s).unwrap();
    s.language_command("/lsp recommend .rs", &mut ui).unwrap();
    assert!(ui.text.contains("orbit@unit"));
    s.language_command("/lsp install orbit", &mut ui).unwrap();
    assert!(ui.text.contains("cancelled"));
    assert!(s.lsp_schema(true).is_none());
    ui.allow = true;
    s.language_command("/lsp install orbit", &mut ui).unwrap();
    assert!(ui.text.contains("1 dependencies"), "{}", ui.text);
    assert!(s.lsp_schema(true).is_some());
    assert!(s.lsp_schema(false).is_none());
    for (input, expected) in [
        (json!({"tools":["Read"]}), false),
        (json!({"tools":["LSP"]}), true),
        (json!({"run_in_background":true}), false),
    ] {
        assert_eq!(
            s.explore_inventory(&input, true).iter().any(|t| t["name"] == "LSP"),
            expected
        );
    }
    assert!(s.language_selection(true, crate::inventory::Surface::Wrapper).is_some());
    let tools = s.inventory(&[], true, false).unwrap();
    assert!(tools.iter().any(|t| t["name"] == "ToolSearch"));
    assert!(!tools.iter().any(|t| t["name"] == "LSP"));
    assert!(s
        .discover(&json!({"query":"select:LSP"}), true)
        .unwrap()
        .contains("LSP"));
    assert!(s
        .inventory(&[], true, false)
        .unwrap()
        .iter()
        .any(|t| t["name"] == "LSP"));
    assert!(lifecycle.needs_finish());
    assert!(!log.exists());
    for file in ["../outside.rs", r"\\host\share\outside.rs", "source.rs:bad.rs"] {
        assert!(query(&mut s, &mut ui, file).is_err());
    }
    assert!(!log.exists());
    let answer = query(&mut s, &mut ui, "source.rs").unwrap();
    assert_eq!(answer["operation"], "hover");
    assert_eq!(answer["filePath"], "source.rs");
    assert!(answer["result"].as_str().unwrap().contains("fresh Orbit"));
    for _ in 0..2 {
        s.language_command("/diagnostics", &mut ui).unwrap();
        assert!(ui.text.contains("Fixture issue"), "{}", ui.text);
    }
    s.feedback(&[], &mut ui).unwrap();
    s.history
        .append("chatgpt", json!({"role":"user","content":"synthetic first turn"}), "")
        .unwrap();
    s.cancel.store(true, Ordering::Release);
    drop(s);
    let mut s = lifecycle.resume_turn(&work, &path, provider(), Arc::default()).unwrap();
    configure(&mut s, &home, &mut ui);
    lifecycle.start(&mut s).unwrap();
    ui.allow = false;
    assert!(query(&mut s, &mut ui, "source.rs").unwrap_err().contains("rejected"));
    ui.allow = true;
    query(&mut s, &mut ui, "source.rs").unwrap();
    let events = trace(&log);
    let hovers: Vec<_> = events
        .iter()
        .filter(|e| e["event"]["method"] == "textDocument/hover")
        .collect();
    assert_eq!(hovers.len(), 2);
    assert_eq!(hovers[0]["pid"], hovers[1]["pid"]);
    assert_eq!(
        hovers[0]["event"]["params"]["position"],
        json!({"line":1,"character":2})
    );
    s.feedback(&[json!({"name":"Bash"})], &mut ui).unwrap();
    assert!(s.history.messages.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .contains("Fixture issue"));
    s.language_command("/diagnostics ignored", &mut ui).unwrap();
    assert!(!ui.text.contains("Fixture issue"));
    let previous = s.language.0.lock().unwrap().diagnostics.clone();
    s.language_command("/lsp clear", &mut ui).unwrap();
    assert!(!Arc::ptr_eq(&previous, &s.language.0.lock().unwrap().diagnostics));
    for phase in [
        "initialization pending",
        "[starting]",
        "[running]",
        "[stopping]",
        "[stopped]",
    ] {
        assert!(
            ui.notices.lock().unwrap().iter().any(|text| text.contains(phase)),
            "missing {phase}"
        );
    }
    query(&mut s, &mut ui, "source.rs").unwrap();
    s.language_command("/diagnostics", &mut ui).unwrap();
    assert!(ui.text.contains("Fixture issue"));
    fs::remove_file(home.join("plugins/known_marketplaces.json")).unwrap();
    let external = Catalog::load(&home, &work, &Startup::default()).unwrap();
    external
        .uninstall("orbit", &mut ui, &std::sync::atomic::AtomicBool::new(false), |_| {})
        .unwrap();
    s.refresh_language_inventory();
    assert!(s.lsp_schema(true).is_none());
    assert!(trace(&log).iter().any(|e| e["event"]["method"] == "exit"));
    lifecycle.finish("other").unwrap();
    assert!(!lifecycle.needs_finish());
}

#[test]
fn a_failed_post_hook_cannot_restore_diagnostics_for_overwritten_text() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, _) = fixture(base.path());
    let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
    let mut ui = Local {
        allow: true,
        ..Default::default()
    };
    configure(&mut s, &home, &mut ui);
    s.extensions = crate::process::Extensions::open(
        &work,
        &json!({"hooks":{"PostToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"exit 2"}]}]}}),
        &s.cancel,
    )
    .unwrap();
    let queue = s.language.0.lock().unwrap().diagnostics.clone();
    let file = "new #λ.rs";
    queue.lock().unwrap().publish("fixture", file, &json!([{"message":"old diagnostic","range":{"start":{"line":0,"character":0},"end":{"line":0,"character":1}}}]));
    assert!(queue.lock().unwrap().snapshot(|_| true).contains("old diagnostic"));
    let error = s
        .call(
            "Write",
            &json!({"file_path":file,"content":"new"}),
            "write",
            &mut ui,
            false,
        )
        .unwrap_err();
    assert!(error.contains("Post hook failed"), "{error}");
    assert_eq!(fs::read_to_string(work.join(file)).unwrap(), "new");
    assert!(!queue.lock().unwrap().snapshot(|_| true).contains("old diagnostic"));
}

#[test]
fn ignored_recommendations_only_count_late_no_and_timeout() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, log) = fixture(base.path());
    let mut ui = Local::default();
    let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
    configure(&mut s, &home, &mut ui);
    for (reply, ms, count) in [
        (1, 27999, 0),
        (1, 28000, 1),
        (0, 30000, 2),
        (1, 30001, 3),
        (1, 29000, 4),
        (1, 28000, 5),
    ] {
        s.apply_offer(
            &s.catalog().unwrap(),
            &mut ui,
            &json!("orbit@unit"),
            &json!(reply),
            Duration::from_millis(ms),
        )
        .unwrap();
        assert_eq!(
            s.catalog().unwrap().state["preferences"]["lspRecommendationIgnoredCount"]
                .as_u64()
                .unwrap_or_default(),
            count
        );
    }
    s.track_language_file("source.rs");
    s.language_idle(&mut ui);
    assert!(ui.actions.is_empty());
    s.language_command("/lsp recommend .rs", &mut ui).unwrap();
    assert!(ui.text.contains("orbit@unit"));
    assert!(!log.exists());
}

#[test]
fn recommendation_yes_needs_install_consent_and_disable_persists() {
    for (reply, allow) in [(0, false), (0, true), (3, false)] {
        let base = tempfile::tempdir().unwrap();
        let (home, work, trace) = fixture(base.path());
        let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
        let mut ui = Local {
            allow,
            reply: json!(reply),
            ..Default::default()
        };
        configure(&mut s, &home, &mut ui);
        s.track_language_file("source.rs");
        s.language_idle(&mut ui);
        if reply == 3 {
            assert_eq!(ui.actions, ["recommend"]);
            assert_eq!(
                s.catalog().unwrap().state["preferences"]["lspRecommendationDisabled"],
                true
            );
        } else {
            assert_eq!(ui.actions, ["recommend", "Install user language plugins"]);
            let expected = if allow { "Successfully installed" } else { "cancelled" };
            assert!(ui.notices.lock().unwrap().iter().any(|text| text.contains(expected)));
        }
        assert_eq!(s.catalog().unwrap().installed("orbit@unit"), allow);
        assert!(!trace.exists());
    }
}

#[test]
fn suggestion_opt_out_and_policy_change_do_not_start_a_server() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, log) = fixture(base.path());
    for reply in [1, 2, 0] {
        let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
        let mut ui = Local {
            reply: json!(reply),
            ..Default::default()
        };
        configure(&mut s, &home, &mut ui);
        s.track_language_file("source.rs");
        s.track_language_file("new.rs");
        assert!(ui.actions.is_empty());
        s.language_idle(&mut ui);
        assert_eq!(ui.actions.len(), usize::from(reply != 0));
        if reply == 1 {
            s.language_command("/lsp clear", &mut ui).unwrap();
            s.language_command("ordinary prompt", &mut ui).unwrap();
            s.track_language_file("after-clear.rs");
            s.language_idle(&mut ui);
            assert_eq!(ui.actions, ["recommend"]);
        }
        s.language_command("/lsp recommend .rs", &mut ui).unwrap();
        assert!(ui.text.contains("orbit@unit"));
        if reply == 0 {
            ui.allow = true;
            s.language_command("/lsp install orbit", &mut ui).unwrap();
            assert!(s.lsp_schema(true).is_some());
            write(
                &work.join(".openclaude/settings.json"),
                json!({"permissions":{"deny":["Read"]}}),
            );
            assert!(query(&mut s, &mut ui, "source.rs").is_err());
            assert!(s.lsp_schema(true).is_none());
        }
    }
    assert!(!log.exists());
}

#[test]
fn a_subdirectory_keeps_the_workspace_server_and_reaches_parent_files() {
    let base = tempfile::tempdir().unwrap();
    let (home, work, log) = fixture(base.path());
    fs::create_dir_all(work.join("sub")).unwrap();
    fs::create_dir_all(work.join("clone/.git")).unwrap();
    fs::write(work.join("clone/source.rs"), "fn other() {}\nother()\n").unwrap();
    let mut ui = Local {
        allow: true,
        ..Local::default()
    };
    let path = base.path().join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut s = Session::open(&work, &path, false, provider(), Arc::default()).unwrap();
    configure(&mut s, &home, &mut ui);
    s.language_command("/lsp install orbit", &mut ui).unwrap();
    s.rebind_workspace(work.join("sub"), &mut ui).unwrap();
    assert!(query(&mut s, &mut ui, "source.rs").is_err());
    assert!(query(&mut s, &mut ui, "../clone/source.rs").is_err());
    let answer = query(&mut s, &mut ui, "../source.rs").unwrap();
    assert!(answer["heading"].as_str().unwrap().contains("../source.rs"));
    let events = trace(&log);
    let root = document::uri(&work.canonicalize().unwrap()).unwrap();
    let started = events.iter().find(|e| e["event"]["method"] == "initialize").unwrap();
    assert_eq!(started["event"]["params"]["rootUri"], json!(root));
    s.language_command("/diagnostics", &mut ui).unwrap();
    assert!(ui.text.contains("Fixture issue"), "{}", ui.text);
    assert!(ui.text.contains("File names are relative to"), "{}", ui.text);
    s.language.close();
}
