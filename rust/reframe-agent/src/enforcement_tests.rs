use super::*;

struct Approved;
impl Ui for Approved {
    fn plan_review(&mut self, view: Value) -> Result<Value, String> {
        if view["action"] == "enter" {
            Ok(json!({"outcome":"enter"}))
        } else {
            Ok(Value::Null)
        }
    }
    fn approve(&mut self, _: &str, _: &Value) -> bool {
        true
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }
}

#[test]
fn checklist_policy_and_snapshots_survive_compaction_without_becoming_messages() {
    struct NoPrompts;
    impl Ui for NoPrompts {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("unexpected approval")
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    let input = json!({"subject":"Review", "description":"Check work"});
    session.policy = permissions::Policy::parse(&json!({"permissions":{"deny":["TaskCreate"]}})).unwrap();
    assert!(session.call("TaskCreate", &input, "a", &mut NoPrompts, false).is_err());
    assert!(session.history.tasks.is_null());
    session.policy = Default::default();
    session.call("TaskCreate", &input, "b", &mut NoPrompts, false).unwrap();
    session
        .call(
            "TodoWrite",
            &json!({"todos":[{"content":"Verify", "activeForm":"Verifying", "status":"in_progress"}]}),
            "c",
            &mut NoPrompts,
            false,
        )
        .unwrap();
    session.history.append("chatgpt", json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"b","content":"created"},{"type":"tool_result","tool_use_id":"c","content":"updated"}]}), "").unwrap();
    let tools = codex_schema::tools(&task_list::codex_schemas());
    let update = tools.iter().find(|t| t["name"] == "TaskUpdate").unwrap();
    assert_eq!(
        update["parameters"]["properties"]["status"]["type"],
        json!(["string", "null"])
    );
    session
        .call(
            "TaskUpdate",
            &json!({"taskId":"1","subject":null,"owner":"QA","status":null,"addBlocks":null}),
            "update",
            &mut NoPrompts,
            false,
        )
        .unwrap();
    let summary = json!({"role":"user","content":"historical summary"});
    session
        .history
        .append("chatgpt", summary.clone(), "compact_boundary")
        .unwrap();
    drop(session);
    let history = History::open(&path, root, "chatgpt", true).unwrap();
    assert_eq!(history.messages, [summary]);
    assert_eq!(
        task_list::apply(&history.tasks, "TaskList", &json!({})).unwrap().1,
        "#1 [pending] Review (QA)"
    );
    assert_eq!(
        todo::display(&history.todos).unwrap(),
        "1 todo item (1 remaining):\n1. [~] Verify"
    );
}

#[test]
fn blocked_task_hooks_preserve_ids_and_the_previous_subject() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    let config = json!({"hooks":{
        "TaskCreated":[{"hooks":[{"type":"command","command":"cat > created.json; exit 2"}]}],
        "TaskCompleted":[{"hooks":[{"type":"command","command":"cat > completed.json; exit 2"}]}]
    }});
    let create = json!({"subject":"Review", "description":"Check work"});
    session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
    assert!(session.checklist("TaskCreate", &create).is_err());
    assert!(session.history.tasks["tasks"]["1"].is_null());
    session.extensions = Default::default();
    session.checklist("TaskCreate", &create).unwrap();
    session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
    assert!(session
        .checklist(
            "TaskUpdate",
            &json!({"taskId":"2","status":"completed","subject":"Changed"})
        )
        .is_err());
    let payload: Value = serde_json::from_slice(&fs::read(root.join("completed.json")).unwrap()).unwrap();
    assert_eq!(payload["task_id"], "2");
    assert_eq!(payload["task_subject"], "Review");
    assert_eq!(session.history.tasks["tasks"]["2"]["status"], "pending");
}

#[test]
fn local_export_never_replaces_a_read_file_or_appends_a_turn() {
    struct Console;
    impl Ui for Console {
        fn approve(&mut self, name: &str, _: &Value) -> bool {
            name == "Write"
        }
        fn delta(&mut self, message: &str) -> Result<(), String> {
            assert!(message.starts_with("Conversation exported to:"));
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    session
        .apply_snapshot(settings::Snapshot::load(root, root, None).unwrap(), &mut Console)
        .unwrap();
    session
        .history
        .append("chatgpt", json!({"role":"user","content":"fixture"}), "")
        .unwrap();
    let before = fs::read(&path).unwrap();
    session.turn("/export report.md", &mut Console).unwrap();
    let report = root.join("report.md");
    assert!(fs::read_to_string(&report).unwrap().contains("fixture"));
    fs::write(&report, "keep me").unwrap();
    session
        .files
        .run(root, "Read", &json!({"file_path":"report.md"}))
        .unwrap();
    assert!(session.turn("/export report.md", &mut Console).is_err());
    assert_eq!(fs::read_to_string(&report).unwrap(), "keep me");
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn explore_hook_matches_agent_type_and_keeps_context_separate_from_user_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    let config = json!({"hooks":{"SubagentStart":[
        {"matcher":"Plan", "hooks":[{"type":"command","command":"exit 2"}]},
        {"matcher":"Explore", "hooks":[{"type":"command","command":r#"cat > start.json && printf '%s' '{"hookSpecificOutput":{"hookEventName":"SubagentStart","additionalContext":"look in src"}}'"#}]}
    ]}});
    session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
    let context = session
        .hook("SubagentStart", json!({"agent_id":"fixture","agent_type":"Explore"}))
        .unwrap();
    let observed: Value = serde_json::from_slice(&fs::read(root.join("start.json")).unwrap()).unwrap();
    assert_eq!(observed["agent_id"], "fixture");
    assert_eq!(observed["session_id"], session.history.id.to_string());
    let message = Session::prompt_message("find crate", &context.context);
    assert_eq!(message["content"][0]["text"], "find crate");
    assert!(message["content"][1]["text"].as_str().unwrap().contains("look in src"));
    assert_eq!(Session::prompt_message("find crate", "")["content"], "find crate");
}

#[test]
fn planning_survives_resume_and_requires_approval_of_exact_document_before_workspace_changes() {
    struct Review(bool);
    impl Ui for Review {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            panic!("Plan decisions must not use a general approval")
        }
        fn plan_review(&mut self, view: Value) -> Result<Value, String> {
            assert_eq!(view["action"], "review");
            assert_eq!(view["plan"], "Check the fixture");
            Ok(if self.0 {
                json!({"outcome":"approve"})
            } else {
                Value::Null
            })
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let open = |resume| {
        Session::open(
            root,
            &path,
            resume,
            Provider::new("chatgpt", "codexplan", None).unwrap(),
            Arc::default(),
        )
        .unwrap()
    };
    let mut session = open(false);
    session
        .call("EnterPlanMode", &json!({}), "enter", &mut Approved, false)
        .unwrap();
    assert!(session
        .call("ExitPlanMode", &json!({}), "empty", &mut Approved, false)
        .is_err());
    session
        .call(
            "Write",
            &json!({"file_path":"session://plan.md","content":"Check the fixture"}),
            "plan",
            &mut Approved,
            false,
        )
        .unwrap();
    session.history.append("chatgpt", Value::Null, "agent_plan").unwrap();
    drop(session);
    let mut session = open(true);
    assert!(session.history.plan.active);
    let write = json!({"file_path":"fixture","content":"yes"});
    assert!(session.call("Write", &write, "write", &mut Approved, false).is_err());
    assert!(session
        .call(
            "ExitPlanMode",
            &json!({"plan":"replacement"}),
            "spoof",
            &mut Approved,
            false
        )
        .is_err());
    assert!(session
        .call("ExitPlanMode", &json!({}), "decline", &mut Review(false), false)
        .is_err());
    assert!(session.history.plan.active);
    let answer = json!({"content":[{"type":"tool_use","id":"approve","name":"ExitPlanMode","input":{}},{"type":"tool_use","id":"stale","name":"Write","input":write}]});
    let results = session
        .results(
            &answer,
            &[json!({"name":"ExitPlanMode"}), json!({"name":"Write"})],
            &mut Review(true),
            false,
        )
        .unwrap();
    assert_eq!(results["content"][1]["is_error"], true);
    assert!(!session.history.plan.active);
    // The refused second call was never shown, so only the decision is reported.
    let notices = session.interview_outcomes(&answer, &results, false);
    assert_eq!(notices, ["Plan approved. Tool permissions did not change."]);
    assert!(!root.join("fixture").exists());
    session.call("Write", &write, "new", &mut Approved, false).unwrap();
    assert_eq!(fs::read_to_string(root.join("fixture")).unwrap(), "yes");
}

#[test]
fn permission_hooks_can_require_or_veto_a_prompt_but_not_approve_it_for_the_user() {
    #[derive(Default)]
    struct Reject(Vec<String>);
    impl Ui for Reject {
        fn approve(&mut self, name: &str, _: &Value) -> bool {
            self.0.push(name.to_owned());
            false
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    let config = json!({"hooks":{
        "PreToolUse":[{"matcher":"TaskList","hooks":[{"type":"command","command":r#"cat >/dev/null && printf '%s' '{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"ask"}}'"#}]}],
        "PermissionRequest":[
            {"matcher":"Write","hooks":[{"type":"command","command":r#"cat >/dev/null && printf '%s' '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny"}}}'"#}]},
            {"matcher":"Write|TaskList","hooks":[{"type":"command","command":r#"cat >/dev/null && printf '%s' '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}'"#}]}
        ],
        "PermissionDenied":[{"matcher":"Write","hooks":[{"type":"command","command":"cat > denied.json"}]}]
    }});
    session.extensions = process::Extensions::open(root, &config, &session.cancel).unwrap();
    let mut ui = Reject::default();
    assert!(session
        .call("TaskList", &json!({}), "a", &mut ui, false)
        .unwrap_err()
        .contains("User rejected"));
    let input = json!({"file_path":"blocked","content":"no"});
    assert!(session
        .call("Write", &input, "b", &mut ui, false)
        .unwrap_err()
        .contains("PermissionRequest"));
    let denied: Value = serde_json::from_slice(&fs::read(root.join("denied.json")).unwrap()).unwrap();
    assert_eq!(denied["tool_input"], input);
    assert_eq!(denied["tool_use_id"], "b");
    assert_eq!(ui.0, ["TaskList"]);
    assert!(!root.join("blocked").exists());
}

#[test]
fn gemini_refuses_gif_before_storage_and_controls_keep_pending_images() {
    struct Console;
    impl Ui for Console {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            true
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("gemini", "gemini-2.5-flash", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    session
        .apply_snapshot(settings::Snapshot::load(root, root, None).unwrap(), &mut Console)
        .unwrap();
    fs::write(root.join("card.gif"), b"GIF89a").unwrap();
    let mut images = Attachments::from_paths(root, &["card.gif".into()]).unwrap();
    session.console_input("/status", &mut images, &mut Console).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(session
        .console_input("look", &mut images, &mut Console)
        .unwrap_err()
        .contains("GIF"));
    assert_eq!(images.blocks.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), before);
    let answer = json!({"content":[{"type":"tool_use","id":"a","name":"Read","input":{"file_path":"card.gif"}}]});
    let reply = session
        .results(&answer, &files::schemas(false), &mut Console, false)
        .unwrap();
    assert_eq!(reply["content"].as_array().unwrap().len(), 1);
    assert_eq!(reply["content"][0]["is_error"], true);
    assert!(reply["content"][0]["content"].as_str().unwrap().contains("GIF"));
}

#[test]
fn rejected_images_are_removed_on_resume_without_splitting_or_replaying_tools() {
    use provider::QueryError;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let open = |resume| {
        Session::open(
            root,
            &path,
            resume,
            Provider::new("chatgpt", "codexplan", None).unwrap(),
            Arc::default(),
        )
        .unwrap()
    };
    let mut s = open(false);
    let image = json!({"type":"image","source":{"type":"base64","data":"/9j/","media_type":"image/jpeg"}});
    let rejected = || {
        Err(provider::client_error(
            "chatgpt",
            400,
            "Bad Request",
            br#"{"error":{"message":"Invalid image for account user@example.test"}}"#,
            &[],
        ))
    };
    s.history
        .append(
            "chatgpt",
            json!({"role":"user","content":[{"type":"text","text":"compare"},image]}),
            "",
        )
        .unwrap();
    assert!(s.finish_query(Err(QueryError::Other("transport".into()))).is_err());
    assert_eq!(s.history.messages.len(), 1);
    let unchanged = |s: &mut Session| {
        let messages = s.history.messages.clone();
        let disk = fs::read(&path).unwrap();
        for (code, message) in [
            (429, "Image rate limit"),
            (401, "Expired login"),
            (400, "Invalid API key"),
            (400, "Your credit balance is too low"),
            (400, "Immediate action required"),
        ] {
            s.provider.test_error = Some((code, json!({"error":{"message":message}}).to_string()));
            let result = s.query(&s.history.messages, &[], &mut Approved, false);
            assert!(s.finish_query(result).unwrap_err().contains(&format!("HTTP {code}")));
            assert_eq!(s.history.messages, messages);
            assert_eq!(fs::read(&path).unwrap(), disk);
            assert!(s
                .compact(&mut Approved, "manual")
                .unwrap_err()
                .contains(&format!("HTTP {code}")));
            assert_eq!(s.history.messages, messages);
            assert_eq!(fs::read(&path).unwrap(), disk);
        }
        s.provider.test_error = None;
    };
    unchanged(&mut s);
    assert!(s.finish_query(rejected()).unwrap_err().contains("Removed"));
    assert!(s.history.messages.is_empty());
    s.history
        .append("chatgpt", json!({"role":"user","content":"original"}), "")
        .unwrap();
    s.history.append("chatgpt",json!({"role":"assistant","content":[{"type":"text","text":"work"},{"type":"tool_use","id":"a","name":"Read","input":{}}]}),"").unwrap();
    s.history
        .append(
            "chatgpt",
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"done"},image]}),
            "",
        )
        .unwrap();
    unchanged(&mut s);
    let error = s.finish_query(rejected()).unwrap_err();
    assert!(error.contains("Removed") && !error.contains("example.test"));
    drop(s);
    let s = open(true);
    assert_eq!(s.history.messages.len(), 3);
    assert_eq!(s.history.messages[2]["content"][0]["tool_use_id"], "a");
    assert!(!json!(s.history.messages).to_string().contains("/9j/"));
    assert_eq!(fs::read_to_string(path).unwrap().matches("snip_boundary").count(), 2);
}

#[test]
fn images_survive_resume_and_follow_all_paired_results_on_each_wire() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = || Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider(), Arc::default()).unwrap();
    session
        .apply_snapshot(settings::Snapshot::load(root, root, None).unwrap(), &mut Approved)
        .unwrap();
    fs::write(root.join("a.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    fs::write(root.join("b.jpg"), b"\xff\xd8\xff").unwrap();
    let images = Attachments::from_paths(root, &["a.png".into(), "b.jpg".into()]).unwrap();
    let prompt = Session::attached_message("compare", "", "", images);
    let answer = json!({"role":"assistant","content":[
            {"type":"tool_use","id":"a","name":"Read","input":{"file_path":"a.png"}},
            {"type":"tool_use","id":"b","name":"Read","input":{"file_path":"b.jpg"}}]});
    let result = session
        .results(&answer, &files::schemas(true), &mut Approved, false)
        .unwrap();
    for message in [prompt, answer, result] {
        session.history.append("chatgpt", message, "").unwrap();
    }
    drop(session);
    fs::remove_file(root.join("a.png")).unwrap();
    let session = Session::open(root, &path, true, provider(), Arc::default()).unwrap();
    let body = json!({"model":"test","messages":session.history.messages});
    let parts = &body["messages"][2]["content"];
    let gem = stream::gemini_request(&body).unwrap();
    let codex = codex::request(&body, None).unwrap();
    for (i, mime) in ["image/png", "image/jpeg"].iter().enumerate() {
        assert_eq!(parts[i]["is_error"], false);
        let src = &parts[i + 2]["source"];
        assert_eq!(src["media_type"], *mime);
        assert_eq!(src, &body["messages"][0]["content"][i + 1]["source"]);
        assert_eq!(gem["contents"][2]["parts"][i + 2]["inlineData"]["data"], src["data"]);
        assert_eq!(gem["contents"][0]["parts"][i + 1]["inlineData"]["mimeType"], *mime);
        assert_eq!(codex["input"][3 + i]["type"], "function_call_output");
        assert_eq!(codex["input"][5]["content"][i], codex["input"][0]["content"][i + 1]);
        assert_eq!(codex["input"][5]["content"][i]["type"], "input_image");
    }
}

#[test]
fn notebook_results_pair_text_before_images_and_allow_null_insert_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("fixture.ipynb");
    let cell = json!({"id":"first","cell_type":"code","metadata":{},"source":["show()\n"],"outputs":[{"output_type":"display_data","data":{"image/png":"iVBO Rw0KGgo=","text/plain":"plot"}}]});
    fs::write(
        &path,
        json!({"nbformat":4,"nbformat_minor":5,"metadata":{"language_info":{"name":"julia"}},"cells":[cell]})
            .to_string(),
    )
    .unwrap();
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let session_path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut session = Session::open(root, &session_path, false, provider, Arc::default()).unwrap();
    session
        .apply_snapshot(settings::Snapshot::load(root, root, None).unwrap(), &mut Approved)
        .unwrap();
    let tools = files::schemas(true);
    let wire = codex_schema::tools(&tools);
    let params = &wire.iter().find(|t| t["name"] == "NotebookEdit").unwrap()["parameters"]["properties"];
    assert_eq!(params["cell_id"]["type"], json!(["string", "null"]));
    assert_eq!(params["cell_type"]["enum"], json!(["code", "markdown", null]));
    let answer = json!({"content":[
        {"type":"tool_use","id":"r","name":"Read","input":{"file_path":path}},
        {"type":"tool_use","id":"i","name":"NotebookEdit","input":{"notebook_path":path,"cell_id":null,"cell_type":"code","edit_mode":"insert","new_source":"start()"}}
    ]});
    let reply = session.results(&answer, &tools, &mut Approved, false).unwrap();
    let blocks = &reply["content"];
    let text = blocks[0]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("<language>julia</language>show()\n") && text.contains("plot"));
    assert!(!text.contains("iVBO"));
    assert_eq!(blocks[1]["tool_use_id"], "i");
    assert_eq!(blocks[1]["is_error"], false);
    assert_eq!(blocks[2]["source"]["data"], "iVBORw0KGgo=");
    let updated: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(updated["cells"][1], cell);
    assert_eq!(updated["cells"][0]["outputs"], json!([]));
}

#[test]
fn guidance_and_map_do_not_authorize_mutations_in_the_same_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("CLAUDE.md"), "fixture guidance").unwrap();
    fs::write(root.join("a.rs"), "pub fn orbit() {}").unwrap();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    session
        .apply_snapshot(settings::Snapshot::load(root, root, None).unwrap(), &mut Approved)
        .unwrap();
    assert!(session.system.contains("fixture guidance"));
    let map = session
        .call(
            "RepoMap",
            &json!({"focus_files":[],"focus_symbols":[]}),
            "map",
            &mut Approved,
            false,
        )
        .unwrap();
    assert!(map.as_str().unwrap().contains("orbit"));
    let tools = files::schemas(true);
    let answer = json!({"content":[
        {"type":"tool_use","id":"w","name":"Write","input":{"file_path":"CLAUDE.md","content":"wrong"}},
        {"type":"tool_use","id":"e","name":"Edit","input":{"file_path":"a.rs","old_string":"orbit","new_string":"wrong"}},
        {"type":"tool_use","id":"g","name":"Glob","input":{"pattern":"*.rs","path":null}},
        {"type":"tool_use","id":"s","name":"Grep","input":{"pattern":"orbit","type":"rust","context":null,"output_mode":null}},
        {"type":"tool_use","id":"r","name":"Read","input":{"file_path":"a.rs","offset":null,"limit":null}},
        {"type":"tool_use","id":"ok","name":"Edit","input":{"file_path":"a.rs","old_string":"orbit","new_string":"moon","replace_all":null}}
    ]});
    let reply = session.results(&answer, &tools, &mut Approved, false).unwrap();
    for (i, id) in ["w", "e", "g", "s", "r", "ok"].into_iter().enumerate() {
        let row = &reply["content"][i];
        assert_eq!(row["tool_use_id"], id);
        assert_eq!(row["is_error"], i < 2, "{row}");
        if i < 2 {
            assert!(row["content"].as_str().unwrap().contains("Read the existing file"));
        }
    }
    assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), "pub fn moon() {}");
    assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), "fixture guidance");
}

#[test]
fn matching_pretool_hook_blocks_write_before_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let config = root.join("hooks.json");
    fs::write(&config, json!({"hooks":{"PreToolUse":[
            {"matcher":"Wri|Edit", "hooks":[{"type":"command","command":"touch wrong"}]},
            {"matcher":"^Wr.*$", "hooks":[{"type":"command","command":r#"cat > observed.json && printf '%s' '{"hookSpecificOutput":{"permissionDecision":"deny"}}'"#}]}
        ]}}).to_string()).unwrap();
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, &path, false, provider, Arc::default()).unwrap();
    let snapshot = settings::Snapshot::load(root, root, Some(&config)).unwrap();
    session.apply_snapshot(snapshot, &mut Approved).unwrap();
    let input = json!({"file_path":"forbidden.txt","content":"not authorized"});
    assert!(session.call("Write", &input, "fixture", &mut Approved, false).is_err());
    let observed: Value = serde_json::from_slice(&fs::read(root.join("observed.json")).unwrap()).unwrap();
    assert_eq!(observed["tool_use_id"], "fixture");
    assert_eq!(observed["tool_input"], input);
    assert!(!root.join("wrong").exists());
    assert!(!root.join("forbidden.txt").exists());
}

/// Interactive console, or a queued host turn that has approvals but no interview channel.
struct Planner {
    queued: bool,
}
impl Ui for Planner {
    fn interviews_allowed(&self) -> bool {
        !self.queued
    }
    fn approve(&mut self, _: &str, _: &Value) -> bool {
        false
    }
    fn delta(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}
fn planning_session(root: &Path, path: &Path, resume: bool, config: Option<&Path>, ui: &mut dyn Ui) -> Session {
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    let mut session = Session::open(root, path, resume, provider, Arc::default()).unwrap();
    // Every model request fails before the network, after the prompt was saved.
    session.provider.test_error = Some((429, "{}".into()));
    let snapshot = settings::Snapshot::load(root, root, config).unwrap();
    session.apply_snapshot(snapshot, ui).unwrap();
    session
}

#[test]
fn audit_prefix_is_a_description_and_entering_is_visible() {
    struct Notices(String);
    impl Ui for Notices {
        fn approve(&mut self, _: &str, _: &Value) -> bool {
            false
        }
        fn delta(&mut self, _: &str) -> Result<(), String> {
            panic!("must not buffer a local result")
        }
        fn status(&mut self, value: Value) -> Result<(), String> {
            if value["kind"] == "plan_notice" {
                self.0.push_str(value["text"].as_str().unwrap());
            }
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut ui = Notices(String::new());
    let mut session = planning_session(root, &path, false, None, &mut ui);
    let description = "audit-log review";
    assert!(session.turn(&format!("/plan {description}"), &mut ui).is_err());
    assert_eq!(session.history.plan.task.as_deref(), Some(description));
    assert!(ui.0.contains("Enabled plan mode"));
}
#[test]
fn planning_task_survives_later_turns_resume_and_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let ui = &mut Planner { queued: false };
    let request = "design a read-only report";
    let mut s = planning_session(root, &path, false, None, ui);
    assert!(s.turn(&format!("/plan {request}"), ui).is_err());
    drop(s);
    let mut s = planning_session(root, &path, true, None, ui);
    assert!(s.turn("use the second option", ui).is_err());
    assert!(s.history.plan.task.as_deref().unwrap().ends_with(request));
    s.save_compaction("summary", "").unwrap();
    drop(s);
    let mut s = planning_session(root, &path, true, None, ui);
    assert!(s.history.plan.task.as_deref().unwrap().ends_with(request));

    // A bare /plan takes the first prompt. An image prompt leaves no shareable task.
    for (image, expected) in [(false, Some("first request")), (true, None)] {
        s.turn("/clear", ui).unwrap();
        s.turn("/plan", ui).unwrap();
        assert!(s.history.plan.task.is_none());
        let mut images = Attachments::default();
        if image {
            fs::write(root.join("a.png"), b"\x89PNG\r\n\x1a\n").unwrap();
            images = Attachments::from_paths(root, &["a.png".into()]).unwrap();
        }
        assert!(s.turn_with_images("first request", &mut images, ui).is_err());
        drop(s);
        s = planning_session(root, &path, true, None, ui);
        assert!(s.turn("use the second option", ui).is_err());
        assert_eq!(s.history.plan.task.as_deref(), expected);
    }
}

#[test]
fn queued_turns_keep_the_static_plan_policy_before_and_after_a_manual_exit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let config = root.join("plan.json");
    fs::write(&config, json!({"permissions":{"defaultMode":"plan"}}).to_string()).unwrap();
    let queued = |resume| {
        let ui = &mut Planner { queued: true };
        let mut s = planning_session(root, &path, resume, Some(&config), ui);
        assert!(!s.history.plan.active);
        assert_eq!(s.policy.mode_name(), "plan");
        assert_eq!(s.policy.decide("Write", &json!({})), permissions::Decision::Deny);
        assert!(s.turn("scheduled work", ui).is_err());
    };
    queued(false);
    let ui = &mut Planner { queued: false };
    let mut s = planning_session(root, &path, true, Some(&config), ui);
    assert!(s.history.plan.active);
    s.turn("/plan leave", ui).unwrap();
    drop(s);
    queued(true);
    let s = planning_session(root, &path, true, Some(&config), ui);
    assert!(!s.history.plan.active);
    assert_eq!(s.policy.mode_name(), "default");
}

#[test]
fn clear_drops_the_goal_with_the_context_but_compaction_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let ui = &mut Planner { queued: false };
    let mut s = planning_session(root, &path, false, None, ui);
    let seed = json!({"role":"user","content":"approved plan"});
    for approval in [false, true] {
        assert!(s.turn("/goal old objective", ui).is_err());
        s.save_compaction("summary", "").unwrap();
        drop(s);
        s = planning_session(root, &path, true, None, ui);
        assert_eq!(s.history.goal.as_deref(), Some("old objective"));
        if approval {
            // A record that cannot be saved leaves the goal in place.
            let oversized = json!({"role":"user","content":"x".repeat(5 * 1024 * 1024)});
            assert!(s.save_clear(s.history.plan.clone(), oversized).is_err());
            assert_eq!(s.history.goal.as_deref(), Some("old objective"));
            s.save_clear(s.history.plan.clone(), seed.clone()).unwrap();
        } else {
            s.turn("/clear", ui).unwrap();
        }
        assert!(s.history.goal.is_none());
        drop(s);
        s = planning_session(root, &path, true, None, ui);
        assert!(s.history.goal.is_none());
    }
    assert_eq!(s.history.messages, [seed]);
    assert!(fs::read_to_string(&path).unwrap().contains("old objective"));
}

#[test]
fn compaction_makes_the_full_planning_reminder_due_again_even_after_resume() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let ui = &mut Planner { queued: false };
    let mut s = planning_session(root, &path, false, None, ui);
    s.turn("/plan", ui).unwrap();
    let reply = json!({"role":"assistant","content":[{"type":"text","text":"exploring"}]});
    s.history.append("chatgpt", reply.clone(), "").unwrap();
    assert!(s.history.plan.reminder(false).is_empty());
    s.save_compaction("summary", "").unwrap();
    assert!(s.history.plan.reminder(false).contains("end-to-end"));
    drop(s);
    let mut s = planning_session(root, &path, true, None, ui);
    assert!(s.history.plan.reminder(false).contains("end-to-end"));
    s.history.append("chatgpt", reply, "").unwrap();
    assert!(s.history.plan.reminder(false).is_empty());
}

#[test]
fn interview_notices_separate_recorded_decisions_from_failures() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let mut s = planning_session(root, &path, false, None, &mut Approved);
    let batch = |calls: &[(&str, Value)]| {
        let calls: Vec<_> = calls
            .iter()
            .map(|(name, input)| json!({"type":"tool_use","id":name,"name":name,"input":input}))
            .collect();
        json!({"content":calls})
    };
    let tools = ["EnterPlanMode", "ExitPlanMode", "Write"].map(|name| json!({"name":name}));
    let draft = |text: &str| json!({"file_path":"session://plan.md","content":text});
    for (calls, expected) in [
        (vec![("EnterPlanMode", json!({}))], vec!["Entered plan mode."]),
        (
            vec![("Write", draft("Step one")), ("ExitPlanMode", json!({}))],
            vec!["Plan draft saved. Not approved.", "Plan not approved: "],
        ),
        (
            vec![("Write", draft("left\u{200e}right"))],
            vec!["Plan draft not saved: "],
        ),
    ] {
        let answer = batch(&calls);
        let result = s.results(&answer, &tools, &mut Approved, false).unwrap();
        let notices = s.interview_outcomes(&answer, &result, false);
        assert_eq!(notices.len(), expected.len(), "{notices:?}");
        for (notice, start) in notices.iter().zip(expected) {
            assert!(notice.starts_with(start), "{notice}");
        }
    }
    assert!(s.history.plan.active);
    assert_eq!(s.history.plan.text, "Step one");
}
