use super::providers::{codex_context_window, model_label, FALLBACK_CONTEXT_WINDOW};
use super::*;

#[test]
fn claude_in_chrome_is_set_by_the_launch_not_left_to_the_cli_when_chosen() {
    let args_of = |launch: Value| {
        let session = json!({ "claudeSessionId": "s1", "launch": launch });
        claude_args(&session, "new", None, false)
    };
    let on = args_of(json!({ "provider": "anthropic", "chrome": true }));
    assert!(on.contains(&"--chrome".to_owned()) && !on.contains(&"--no-chrome".to_owned()));
    let off = args_of(json!({ "provider": "anthropic", "chrome": false }));
    assert!(off.contains(&"--no-chrome".to_owned()) && !off.contains(&"--chrome".to_owned()));
    let unset = args_of(json!({ "provider": "anthropic" }));
    assert!(!unset.iter().any(|a| a == "--chrome" || a == "--no-chrome"));
}

#[test]
fn the_host_gives_sessions_its_thread_tools() {
    let config: Value =
        serde_json::from_str(&thread_tools_config("C:/h/reframe-host.exe", 4100, "tok", "s 1", None)).unwrap();
    assert_eq!(
        config,
        json!({ "mcpServers": { "reframe": { "type": "stdio", "command": "C:/h/reframe-host.exe",
            "args": ["--thread-tools", "http://127.0.0.1:4100/hook/s%201/OpenThread", "tok"] } } })
    );
    let config: Value = serde_json::from_str(&thread_tools_config(
        "C:/h/reframe-host.exe",
        4100,
        "tok",
        "s",
        Some("D:/p/tasks"),
    ))
    .unwrap();
    assert_eq!(
        config["mcpServers"]["reframe"]["args"],
        json!([
            "--thread-tools",
            "http://127.0.0.1:4100/hook/s/OpenThread",
            "tok",
            "D:/p/tasks"
        ])
    );
}

#[test]
fn chatgpt_threads_get_the_newest_tier_models_as_their_aliases() {
    let tiers = json!({ "opus": "gpt-6.2-sol", "sonnet": "gpt-6.1-terra", "haiku": "gpt-6-luna" });
    let content: Value = serde_json::from_str(&hook_settings_json(
        4100,
        "tok",
        "s",
        None,
        None,
        None,
        provider_settings(None, Some(&tiers), None),
    ))
    .unwrap();
    let env = &content["env"];
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "gpt-6.2-sol[1m]");
    assert_eq!(env["ANTHROPIC_CUSTOM_MODEL_OPTION"], "gpt-6.2-sol[1m]");
    assert_eq!(env["ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"], "GPT-6.2 Sol");
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "gpt-6.1-terra[1m]");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "gpt-6-luna[1m]");
    assert_eq!(env["ANTHROPIC_SMALL_FAST_MODEL"], "gpt-6-luna[1m]");
    // Without a tier catalog the user's settings decide the aliases; the window still has its fallback.
    let none: Value = serde_json::from_str(&hook_settings_json(
        4100,
        "tok",
        "s",
        None,
        None,
        None,
        provider_settings(None, None, None),
    ))
    .unwrap();
    assert!(none["env"].get("ANTHROPIC_DEFAULT_OPUS_MODEL").is_none());
    assert_eq!(none["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "272000");
    let anthropic: Value = serde_json::from_str(&hook_settings_json(
        4100,
        "tok",
        "s",
        None,
        None,
        None,
        provider_settings(Some("anthropic"), Some(&tiers), None),
    ))
    .unwrap();
    assert_eq!(anthropic["env"]["ANTHROPIC_DEFAULT_OPUS_MODEL"], "claude-opus-5-6[1m]");
    assert_eq!(
        anthropic["env"]["ANTHROPIC_DEFAULT_SONNET_MODEL"],
        "claude-sonnet-5-6[1m]"
    );
    assert_eq!(anthropic["env"]["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "");
    assert_eq!(anthropic["env"]["ANTHROPIC_MODEL"], "");
    assert!(anthropic["env"].get("CLAUDE_CODE_AUTO_COMPACT_WINDOW").is_none());
    assert!(anthropic["env"].get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").is_none());
    assert_eq!(model_label("gpt-6-luna"), "GPT-6 Luna");
}

#[test]
fn the_agents_get_their_task_list_tools_only_when_asked() {
    for provider in [Some("anthropic"), Some("openai")] {
        let with = |input: Value| with_task_list(provider_settings(provider, None, None), &input);
        assert_eq!(
            with(json!({ "taskList": true }))["env"]["CLAUDE_CODE_ENABLE_TODO_TOOLS"],
            "1"
        );
        for input in [json!({ "taskList": false }), json!({})] {
            assert!(with(input)["env"].get("CLAUDE_CODE_ENABLE_TODO_TOOLS").is_none());
        }
    }
}

#[test]
fn chatgpt_threads_compact_at_their_models_codex_window() {
    let fs = FixtureFs(json!({ "files": {
        "C:\\Users\\u\\.codex\\models_cache.json": r#"{"models":[
            {"slug":"gpt-6.2-sol","context_window":500000},
            {"slug":"gpt-6.3-astra","context_window":272000}]}"#,
        "D:\\codex\\models_cache.json": r#"{"models":[{"slug":"gpt-6.2-sol","context_window":400000}]}"#
    } }));
    let mut env = Env::new();
    env.insert("USERPROFILE".into(), json!("C:\\Users\\u"));
    let tiers = json!({ "opus": "gpt-6.2-sol", "haiku": "gpt-6-luna" });
    let window = |env: &Env, model: &str| codex_context_window(&fs, env, model, Some(&tiers));
    assert_eq!(window(&env, "gpt-6.2-sol"), Some(500_000));
    assert_eq!(window(&env, "gpt-6.2-sol-fast[1m]"), Some(500_000));
    assert_eq!(window(&env, "gpt-6.2-sol-ultrafast"), Some(500_000));
    assert_eq!(window(&env, "GPT-6.2-Sol-fast-daybreak"), Some(500_000));
    assert_eq!(window(&env, "opus[1m]"), Some(500_000));
    assert_eq!(window(&env, "gpt-6.3-astra"), Some(272_000));
    assert_eq!(window(&env, "gpt-9-unknown"), None);
    assert_eq!(window(&env, "haiku"), None);
    env.insert("CODEX_HOME".into(), json!("D:\\codex"));
    assert_eq!(window(&env, "gpt-6.2-sol"), Some(400_000));
    let mut base = Env::new();
    base.insert("claude_code_auto_compact_window".into(), json!("272000"));
    base.insert("Path".into(), json!("C:\\w"));
    assert!(provider_env(base.clone(), Some("anthropic"))
        .get("claude_code_auto_compact_window")
        .is_none());
    assert_eq!(provider_env(base, None)["claude_code_auto_compact_window"], "272000");
    let settings = provider_settings(Some("openai"), None, Some(500_000));
    assert_eq!(settings["env"]["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "500000");
    assert_eq!(settings["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "500000");
    // Not in the catalog: only where it compacts, as before; the model's window is left to Claude Code.
    let unlisted = provider_settings(Some("openai"), None, None);
    assert!(unlisted["env"].get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").is_none());
    assert_eq!(
        unlisted["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
        FALLBACK_CONTEXT_WINDOW.to_string()
    );
}

#[test]
fn stage_recall_command_hook_only_matches_compaction_and_needs_a_relay() {
    let relay = "C:/h/reframe-host.exe";
    let settings = |relay| {
        serde_json::from_str::<Value>(&hook_settings_json(
            4100,
            "tok",
            "thread",
            None,
            None,
            relay,
            Map::new(),
        ))
        .unwrap()
    };
    let configured = settings(Some(relay));
    assert_eq!(
        configured["hooks"]["PreCompact"][0]["hooks"][0]["url"],
        "http://127.0.0.1:4100/hook/thread/PreCompact"
    );
    let start = &configured["hooks"]["SessionStart"][0];
    assert_eq!(start["matcher"], "compact");
    assert_eq!(start["hooks"][0]["type"], "command");
    assert_eq!(
        start["hooks"][0]["command"],
        "\"C:/h/reframe-host.exe\" --stage-recall http://127.0.0.1:4100/hook/thread/SessionStart tok"
    );
    assert_eq!(
        start["hooks"][1]["command"],
        "\"C:/h/reframe-host.exe\" --stage-recall http://127.0.0.1:4100/hook/thread/SessionStart tok facts"
    );
    let skills = &configured["hooks"]["SessionStart"][1];
    assert_eq!(skills["matcher"], "startup|resume|clear|compact");
    assert_eq!(skills["hooks"].as_array().unwrap().len(), 6);
    assert_eq!(
        skills["hooks"][0]["command"],
        "\"C:/h/reframe-host.exe\" --stage-recall http://127.0.0.1:4100/hook/thread/SessionStart tok skill-0"
    );
    assert!(settings(None)["hooks"].get("SessionStart").is_none());
}

#[test]
fn messages_to_other_threads_are_tagged_by_the_host() {
    let hook = message_tag_hook("C:/h/reframe-host.exe", None);
    let content: Value = serde_json::from_str(&hook_settings_json(
        4100,
        "tok",
        "s",
        None,
        Some(hook),
        None,
        provider_settings(None, None, None),
    ))
    .unwrap();
    let pre = &content["hooks"]["PreToolUse"][0];
    assert_eq!(pre["matcher"], json!("SendMessage"));
    assert_eq!(
        pre["hooks"][0]["command"],
        json!("\"C:/h/reframe-host.exe\" --tag-message openai")
    );
    let anthropic = message_tag_hook("C:/h/reframe-host.exe", Some("anthropic"));
    assert!(anthropic[0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .ends_with(" anthropic"));
    assert_eq!(content["hooks"]["PreToolUse"][1]["matcher"], json!("CronCreate"));
    let none: Value = serde_json::from_str(&hook_settings_json(
        4100,
        "tok",
        "s",
        None,
        None,
        None,
        provider_settings(None, None, None),
    ))
    .unwrap();
    let cron = &none["hooks"]["PreToolUse"];
    assert_eq!(cron.as_array().unwrap().len(), 2);
    assert_eq!(cron[1]["matcher"], json!(DELETE_GUARD_MATCHER));
    assert_eq!(
        cron[1]["hooks"][0]["url"],
        json!("http://127.0.0.1:4100/hook/s/PreToolUse")
    );
    assert_eq!(
        content["hooks"]["PreToolUse"][2]["matcher"],
        json!(DELETE_GUARD_MATCHER)
    );
    for event in ["PostToolUse", "PostToolUseFailure"] {
        let group = &none["hooks"][event][0];
        assert_eq!(group["matcher"], json!("Bash|PowerShell|Monitor"));
        assert_eq!(
            group["hooks"][0]["url"],
            json!(format!("http://127.0.0.1:4100/hook/s/{event}"))
        );
    }
    assert_eq!(cron[0]["matcher"], json!("CronCreate"));
    assert_eq!(
        cron[0]["hooks"][0]["url"],
        json!("http://127.0.0.1:4100/hook/s/PreToolUse")
    );
}

#[test]
fn status_line_is_captured_and_relayed_to_the_users_own() {
    let home = "C:/u/.claude";
    let settings = win32_join(&[home, "settings.json"]);
    let with = |text: &str| FixtureFs(json!({ "files": { settings.clone(): text } }));
    let relay = Some("C:/h/reframe-host.exe");
    // No status line of the user's (no settings, or none set): curl posts the input.
    let direct = status_line_settings(&FixtureFs(json!({})), 4100, "tok", "s 1", home, relay).unwrap();
    let unset = status_line_settings(&with(r#"{"theme":"dark"}"#), 4100, "tok", "s 1", home, relay);
    assert_eq!(unset.as_ref(), Some(&direct));
    assert!(direct["command"].as_str().unwrap().starts_with("curl.exe "));
    assert!(direct["command"]
        .as_str()
        .unwrap()
        .contains("http://127.0.0.1:4100/hook/s%201/StatusLine"));
    // The user's own: relayed through the host, its other settings kept.
    let own = with(r#"{"statusLine":{"type":"command","command":"\"C:/x.exe\" go","padding":0}}"#);
    let relayed = status_line_settings(&own, 4100, "tok", "s 1", home, relay).unwrap();
    let hex: String = "\"C:/x.exe\" go".bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        relayed["command"],
        json!(format!(
            "\"C:/h/reframe-host.exe\" --status-line-relay http://127.0.0.1:4100/hook/s%201/StatusLine tok {hex}"
        ))
    );
    assert_eq!(relayed["padding"], json!(0));
    // Without a relay the user's status line is left alone.
    assert_eq!(status_line_settings(&own, 4100, "tok", "s 1", home, None), None);
    // Settings that are not JSON count as a status line of the user's that cannot be relayed.
    assert_eq!(status_line_settings(&with("{"), 4100, "tok", "s 1", home, relay), None);
}

/// A fixture's made-up disk (spawn-plan.fixtures.test.ts fixtureFs).
pub(super) struct FixtureFs(pub(super) Value);

impl PlanFs for FixtureFs {
    fn is_file(&self, file: &str) -> bool {
        self.0["files"].get(file).is_some()
    }
    fn read_file(&self, file: &str) -> Option<String> {
        self.0["files"].get(file).and_then(Value::as_str).map(str::to_owned)
    }
    fn exists(&self, file: &str) -> bool {
        self.is_file(file) || self.is_dir(file)
    }
    fn is_dir(&self, dir: &str) -> bool {
        self.0["dirs"].as_array().is_some_and(|d| d.iter().any(|x| x == dir))
    }
    fn transcript_exists(&self, home: &str, id: &str) -> bool {
        self.0["transcripts"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x[0] == home && x[1] == id))
    }
}

#[test]
fn matches_the_shared_fixtures() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test/spawn-plan-fixtures");
    let mut names: Vec<_> = fs::read_dir(root.join("inputs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".json"))
        .collect();
    names.sort();
    assert!(names.len() > 30);
    let mut failed = Vec::new();
    for name in &names {
        let fixture: Value = serde_json::from_slice(&fs::read(root.join("inputs").join(name)).unwrap()).unwrap();
        let plan = spawn_plan(&fixture["input"], &FixtureFs(fixture["fs"].clone())).unwrap();
        let actual = serde_json::to_string_pretty(&plan).unwrap() + "\n";
        let expected = fs::read_to_string(root.join("expected").join(name))
            .unwrap()
            .replace("\r\n", "\n");
        if actual != expected {
            failed.push(format!("{name}:\n{actual}"));
        }
    }
    assert!(
        failed.is_empty(),
        "differs from the TypeScript plans:\n{}",
        failed.join("\n")
    );
}

#[test]
fn a_gemini_thread_runs_agy_with_its_hooks_and_thread_tools() {
    let agy = "C:\\u\\AppData\\Local\\Microsoft\\WinGet\\Links\\agy.exe";
    let home = "C:\\u\\.gemini\\antigravity-cli";
    let input = |mode: &str, launch: Value, used: bool| {
        json!({
            "session": { "id": "s1", "claudeSessionId": "c1", "cwd": "D:\\p", "launch": launch, "used": used },
            "mode": mode, "env": { "USERPROFILE": "C:\\u", "LOCALAPPDATA": "C:\\u\\AppData\\Local", "Path": "C:\\w" },
            "claudeHome": "C:\\u\\.claude", "settingsDir": "D:\\r\\hooks", "hooks": { "port": 4100, "token": "tok" },
            "statusLineRelay": "C:\\h\\reframe-host.exe", "tasksDir": "D:\\r\\tasks",
        })
    };
    let transcript = agy_transcript(home, "c1");
    let fs = FixtureFs(json!({ "files": { agy: "", transcript.clone(): "" }, "dirs": ["D:\\p"] }));
    let launch = json!({ "provider": "gemini", "model": "gemini-4-neon", "effort": "high", "permissionMode": "bypassPermissions",
        "initialPrompt": "hi", "addDirs": ["D:\\x"] });
    let plan = spawn_plan(&input("new", launch.clone(), false), &fs).unwrap();
    assert_eq!(plan["ok"], json!(true));
    assert_eq!(plan["file"], json!(agy));
    assert_eq!(
        plan["args"],
        json!([
            "--model",
            "gemini-4-neon-high",
            "--dangerously-skip-permissions",
            "--add-dir",
            "D:\\r\\hooks\\s1-agy",
            "--add-dir",
            "D:\\x",
            "-i",
            "hi"
        ])
    );
    assert_eq!(plan["env"]["REFRAME_SESSION"], json!("s1"));
    assert_eq!(plan["env"]["AGY_CLI_DISABLE_AUTO_UPDATE"], json!("true"));
    assert_eq!(plan["meta"], json!({ "agy": { "home": home, "conversationId": "c1" } }));
    assert!(plan.get("settings").is_none());
    let files = plan["files"].as_array().unwrap();
    assert_eq!(files[0]["file"], json!("D:\\r\\hooks\\s1-agy\\.agents\\hooks.json"));
    let hooks: Value = serde_json::from_str(files[0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        hooks["reframe"]["Stop"][0]["command"],
        json!("\"C:\\h\\reframe-host.exe\" --agy-hook http://127.0.0.1:4100/hook/s1/ tok Stop")
    );
    let guard = &hooks["reframe"]["PreToolUse"][0];
    assert_eq!(guard["matcher"], json!(AGY_DELETE_GUARD_MATCHER));
    assert_eq!(
        guard["hooks"][0]["command"],
        json!(r#""C:\h\reframe-host.exe" --agy-hook http://127.0.0.1:4100/hook/s1/ tok PreToolUse allow"#)
    );
    let tools: Value = serde_json::from_str(files[1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        tools["mcpServers"]["reframe"]["args"],
        json!([
            "--thread-tools",
            "http://127.0.0.1:4100/hook/s1/OpenThread",
            "tok",
            "D:\\r\\tasks"
        ])
    );
    // Resumed: its conversation, no first prompt again.
    let resumed = spawn_plan(&input("resume", launch.clone(), true), &fs).unwrap();
    assert_eq!(resumed["mode"], json!("resume"));
    assert_eq!(
        &resumed["args"].as_array().unwrap()[..2],
        &[json!("--conversation"), json!("c1")]
    );
    assert!(!resumed["args"].as_array().unwrap().contains(&json!("-i")));
    // Without agy, or a used conversation agy has no transcript of: the tile says why.
    let no_agy = FixtureFs(json!({ "dirs": ["D:\\p"] }));
    assert_eq!(
        spawn_plan(&input("new", launch.clone(), false), &no_agy).unwrap()["error"],
        json!("agyNotFound")
    );
    let gone = FixtureFs(json!({ "files": { agy: "" }, "dirs": ["D:\\p"] }));
    assert_eq!(
        spawn_plan(&input("resume", launch, true), &gone).unwrap()["error"],
        json!("transcriptMissing")
    );
    // The effort picks agy's variant of the model.
    assert_eq!(agy_model("gemini-4-neon", Some("max")), "gemini-4-neon-xhigh");
    assert_eq!(agy_model("gemini-4-carbon", Some("xhigh")), "gemini-4-carbon-high");
    assert_eq!(agy_model("gemini-4-carbon", Some("low")), "gemini-4-carbon-low");
    assert_eq!(agy_model("gemini-4-hydrogen", None), "gemini-4-hydrogen-high");
    assert_eq!(agy_model("gemini-4-neon-xhigh", Some("low")), "gemini-4-neon-xhigh");
    assert_eq!(
        agy_model("gemini-pro-orchestrator-neon", Some("low")),
        "gemini-pro-orchestrator-neon"
    );
    // agy on PATH comes first; the other permission modes.
    let on_path = FixtureFs(json!({ "files": { "C:\\w\\agy.exe": "", agy: "" }, "dirs": ["D:\\p"] }));
    let plan = spawn_plan(
        &input(
            "new",
            json!({ "provider": "gemini", "permissionMode": "acceptEdits" }),
            false,
        ),
        &on_path,
    )
    .unwrap();
    assert_eq!(plan["file"], json!("C:\\w\\agy.exe"));
    assert_eq!(
        &plan["args"].as_array().unwrap()[..2],
        &[json!("--mode"), json!("accept-edits")]
    );
}

#[test]
fn refuses_bad_input() {
    assert!(spawn_plan(&json!({}), &RealFs).is_err());
    let input = json!({ "session": { "id": "a", "claudeSessionId": "b", "cwd": "c" }, "mode": "fresh", "env": {}, "claudeHome": "h", "settingsDir": "d", "hooks": { "port": 1, "token": "t" } });
    assert_eq!(
        spawn_plan(&input, &RealFs).unwrap_err(),
        "freshClaudeSessionId is required"
    );
}

#[test]
fn normalises_paths_as_node() {
    assert_eq!(win32_join(&["C:/a//b/", "x.json"]), "C:\\a\\b\\x.json");
    assert_eq!(win32_join(&["C:\\a\\npm", "..\\pnpm\\x.js"]), "C:\\a\\pnpm\\x.js");
    assert_eq!(win32_join(&["\\\\server\\share\\d", "f"]), "\\\\server\\share\\d\\f");
    assert_eq!(win32_dirname("C:\\a\\b.cmd"), "C:\\a");
    assert_eq!(win32_dirname("C:\\b.cmd"), "C:\\");
    assert_eq!(encode_uri_component("s 1/é?"), "s%201%2F%C3%A9%3F");
}
