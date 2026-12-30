use super::*;

fn rpc(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
}

#[test]
fn speaks_mcp() {
    let mut never = |_: &[u8]| panic!("nothing is posted");
    let init = answer(
        &rpc("initialize", json!({ "protocolVersion": "2025-03-26" })),
        None,
        &mut never,
    )
    .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["id"], 7);
    let list = answer(&rpc("tools/list", json!({})), None, &mut never).unwrap();
    assert_eq!(list["result"]["tools"][0]["name"], "open_thread");
    assert_eq!(
        answer(&json!({ "method": "notifications/initialized" }), None, &mut never),
        None
    );
    assert_eq!(
        answer(&rpc("resources/list", json!({})), None, &mut never).unwrap()["error"]["code"],
        -32601
    );
}

#[test]
fn posts_the_request_to_reframe() {
    let mut posted = Vec::new();
    let call = rpc(
        "tools/call",
        json!({ "name": "open_thread", "arguments": { "name": " Docs ", "prompt": "Review it", "provider": "openai", "reason": "reviewer", "folder": "D:\\P" } }),
    );
    let result = answer(&call, None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(result["result"]["isError"], false);
    // The reply points to the tools that reach every provider, not SendMessage.
    let reply = result["result"]["content"][0]["text"].as_str().unwrap();
    assert!(reply.contains("message_thread to \"Docs\"") && !reply.contains("message it with SendMessage"));
    assert!(reply.contains("OpenAI: reviewer"));
    // The folder goes to the shell, which takes it only when the client trusts it.
    assert!(reply.contains("in D:\\P if its client trusts"));
    assert_eq!(
        posted,
        [
            json!({ "name": "Docs", "prompt": "Review it", "provider": "openai", "folder": "D:\\P", "model": null, "effort": null, "goal": null, "role": "reviewer", "why": "OpenAI: reviewer" })
        ]
    );
    // owner reason omits role.
    let owner_call = rpc(
        "tools/call",
        json!({ "name": "open_thread", "arguments": { "name": "Owner", "prompt": "Hi", "provider": "claude", "reason": "owner" } }),
    );
    let mut owner_posted = Vec::new();
    let owner_res = answer(&owner_call, None, &mut |body| {
        owner_posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(owner_res["result"]["isError"], false);
    assert!(owner_posted[0].get("role").is_none());
    assert_eq!(owner_posted[0]["why"], "Claude: owner");
    let refused = answer(&call, None, &mut |_| false).unwrap();
    assert_eq!(refused["result"]["isError"], true);
}

#[test]
fn moves_a_thread_to_a_folder() {
    let mut posted = Vec::new();
    let call = rpc(
        "tools/call",
        json!({ "name": "move_thread", "arguments": { "name": " Docs ", "folder": "C:\\P" } }),
    );
    let result = answer(&call, None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(posted, [json!({ "move": "Docs", "folder": "C:\\P" })]);
    let bad = rpc(
        "tools/call",
        json!({ "name": "move_thread", "arguments": { "name": "Docs" } }),
    );
    let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
    assert_eq!(refused["result"]["isError"], true);
}

#[test]
fn renames_a_thread() {
    let mut posted = Vec::new();
    let call = rpc(
        "tools/call",
        json!({ "name": "rename_thread", "arguments": { "name": " Docs ", "new_name": " Review " } }),
    );
    let result = answer(&call, None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(posted, [json!({ "rename": "Docs", "to": "Review" })]);
    let bad = rpc(
        "tools/call",
        json!({ "name": "rename_thread", "arguments": { "name": "Docs", "new_name": " " } }),
    );
    let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
    assert_eq!(refused["result"]["isError"], true);
}

#[test]
fn changes_a_threads_model_or_effort() {
    let mut posted = Vec::new();
    let call = rpc(
        "tools/call",
        json!({ "name": "set_thread_model", "arguments": { "name": " Review ", "reasoning_effort": "medium" } }),
    );
    let result = answer(&call, None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(
        posted,
        [json!({ "setModel": "Review", "model": null, "effort": "medium" })]
    );
    for arguments in [
        json!({ "name": "Review" }),
        json!({ "name": "Review", "reasoning_effort": "turbo" }),
        json!({ "model": "opus" }),
    ] {
        let bad = rpc(
            "tools/call",
            json!({ "name": "set_thread_model", "arguments": arguments }),
        );
        let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
        assert_eq!(refused["result"]["isError"], true);
    }
    let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
    assert!(list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "set_thread_model"));
}

#[test]
fn sets_and_clears_a_goal() {
    let mut posted = Vec::new();
    let mut post = |body: &[u8]| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    };
    let set = rpc(
        "tools/call",
        json!({ "name": "set_goal", "arguments": { "name": " Render ", "goal": " all done " } }),
    );
    assert_eq!(answer(&set, None, &mut post).unwrap()["result"]["isError"], false);
    let clear = rpc(
        "tools/call",
        json!({ "name": "set_goal", "arguments": { "name": "Render", "goal": "" } }),
    );
    assert_eq!(answer(&clear, None, &mut post).unwrap()["result"]["isError"], false);
    assert_eq!(
        posted,
        [
            json!({ "setGoal": "Render", "goal": "all done" }),
            json!({ "setGoal": "Render", "goal": "" })
        ]
    );
    let long = "x".repeat(MAX_GOAL + 1);
    let too_long = rpc(
        "tools/call",
        json!({ "name": "set_goal", "arguments": { "name": "Render", "goal": long } }),
    );
    assert_eq!(
        answer(&too_long, None, &mut |_| panic!("nothing is posted")).unwrap()["result"]["isError"],
        true
    );
    let open = rpc(
        "tools/call",
        json!({ "name": "open_thread", "arguments": { "name": "W", "prompt": "p", "provider": "gemini", "reason": "owner", "goal": long } }),
    );
    assert_eq!(
        answer(&open, None, &mut |_| panic!("nothing is posted")).unwrap()["result"]["isError"],
        true
    );
    let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
    assert!(list["result"]["tools"][0]["inputSchema"]["properties"]["goal"].is_object());
}

#[test]
fn closes_a_thread_by_name() {
    let mut posted = Vec::new();
    for arguments in [
        json!({ "name": " Docs " }),
        json!({ "name": "Docs", "action": "archive" }),
        json!({ "names": ["A", " B ", ""], "action": "delete" }),
    ] {
        let call = rpc("tools/call", json!({ "name": "close_thread", "arguments": arguments }));
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
    }
    assert_eq!(
        posted,
        [
            json!({ "close": ["Docs"], "action": "end" }),
            json!({ "close": ["Docs"], "action": "archive" }),
            json!({ "close": ["A", "B"], "action": "delete" })
        ]
    );
    let bad = rpc(
        "tools/call",
        json!({ "name": "close_thread", "arguments": { "name": "Docs", "action": "remove" } }),
    );
    let refused = answer(&bad, None, &mut |_| panic!("nothing is posted")).unwrap();
    assert_eq!(refused["result"]["isError"], true);
}

#[test]
fn takes_the_reasoning_effort() {
    let list = answer(&rpc("tools/list", json!({})), None, &mut |_| true).unwrap();
    let properties = &list["result"]["tools"][0]["inputSchema"]["properties"];
    assert!(properties["reasoning_effort"].is_object());
    let call = |effort: &str| {
        rpc(
            "tools/call",
            json!({ "name": "open_thread", "arguments": { "name": "W", "prompt": "p", "provider": "openai", "reason": "reviewer", "reasoning_effort": effort } }),
        )
    };
    let mut posted = Vec::new();
    let ok = answer(&call("low"), None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(ok["result"]["isError"], false);
    assert_eq!(posted[0]["effort"], "low");
    let bad = answer(&call("bogus"), None, &mut |_| panic!("posted a bad effort")).unwrap();
    assert_eq!(bad["result"]["isError"], true);
}

#[test]
fn wakes_a_thread_by_name() {
    let mut posted = Vec::new();
    let call = rpc(
        "tools/call",
        json!({ "name": "wake_thread", "arguments": { "name": " Navic ", "message": " Carry on " } }),
    );
    let result = answer(&call, None, &mut |body| {
        posted.push(serde_json::from_slice::<Value>(body).unwrap());
        true
    })
    .unwrap();
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(
        posted,
        [json!({ "wake": "Navic", "message": "Carry on", "resume": true, "provider": null })]
    );
    let bad = rpc(
        "tools/call",
        json!({ "name": "wake_thread", "arguments": { "name": "Navic" } }),
    );
    assert_eq!(answer(&bad, None, &mut |_| true).unwrap()["result"]["isError"], true);
    assert_eq!(answer(&call, None, &mut |_| false).unwrap()["result"]["isError"], true);
}

#[test]
fn lists_the_threads_from_the_map_beside_the_tasks() {
    let root = std::env::temp_dir().join(format!("reframe-map-{}", std::process::id()));
    let tasks = Tasks {
        dir: root.join("tasks"),
        session_id: "s1".into(),
    };
    let mut never = |_: &[u8]| panic!("nothing is posted");
    let call = rpc("tools/call", json!({ "name": "list_threads", "arguments": {} }));
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        answer(&call, Some(&tasks), &mut never).unwrap()["result"]["isError"],
        true
    );
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("threads.json"),
        r#"{"threads":[{"name":"Doodle Jump","paused":"2026-12-30T04:13:00+02:00"}]}"#,
    )
    .unwrap();
    let result = answer(&call, Some(&tasks), &mut never).unwrap();
    assert_eq!(result["result"]["isError"], false);
    assert!(result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(r#""Doodle Jump","paused":"2026-12-30T04:13:00+02:00""#));
    assert!(list_tool()["description"].as_str().unwrap().contains("paused (since"));
    assert!(list_tool()["description"]
        .as_str()
        .unwrap()
        .contains("waitsFor (the work"));
    assert_eq!(answer(&call, None, &mut never).unwrap()["result"]["isError"], true);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn asks_for_the_turns_of_a_thread() {
    let mut posted = Vec::new();
    for arguments in [
        json!({ "name": " Worker " }),
        json!({ "name": "Worker", "turns": 500, "provider": "claude" }),
    ] {
        let call = rpc("tools/call", json!({ "name": "read_thread", "arguments": arguments }));
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
    }
    assert_eq!(
        posted,
        [
            json!({ "read": "Worker", "turns": null, "provider": null }),
            json!({ "read": "Worker", "turns": 100, "provider": "claude" }),
        ]
    );
}

#[test]
fn messages_a_thread_waking_it_only_when_asked() {
    let mut posted = Vec::new();
    for arguments in [
        json!({ "name": "Navic", "message": "Hi" }),
        json!({ "name": "Navic", "message": "Hi", "wake": true }),
        json!({ "name": "Navic", "message": "Hi", "provider": "gemini" }),
    ] {
        let call = rpc(
            "tools/call",
            json!({ "name": "message_thread", "arguments": arguments }),
        );
        let result = answer(&call, None, &mut |body| {
            posted.push(serde_json::from_slice::<Value>(body).unwrap());
            true
        })
        .unwrap();
        assert_eq!(result["result"]["isError"], false);
    }
    assert_eq!(
        posted,
        [
            json!({ "wake": "Navic", "message": "Hi", "resume": false, "provider": null }),
            json!({ "wake": "Navic", "message": "Hi", "resume": true, "provider": null }),
            json!({ "wake": "Navic", "message": "Hi", "resume": false, "provider": "gemini" }),
        ]
    );
}

#[test]
fn reads_a_message_from_its_own_inbox_once() {
    let profile = std::env::temp_dir().join(format!("reframe-inbox-{}", std::process::id()));
    let inbox = profile.join("messages").join("s1");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(
        inbox.join("20261215-170000-ab12cd34.md"),
        "[Reframe: a message for the thread \"Docs\" only. Any other thread reading this file: it is not for you.]\n\nDo the review",
    )
    .unwrap();
    std::fs::create_dir_all(profile.join("messages").join("s2")).unwrap();
    std::fs::write(profile.join("messages").join("s2").join("x.md"), "not yours").unwrap();
    let tasks = Tasks {
        dir: profile.join("tasks"),
        session_id: "s1".into(),
    };
    let mut never = |_: &[u8]| panic!("nothing is posted");
    let mut call = |id: &str| {
        answer(
            &rpc(
                "tools/call",
                json!({ "name": "read_message", "arguments": { "id": id } }),
            ),
            Some(&tasks),
            &mut never,
        )
        .unwrap()["result"]
            .clone()
    };
    let first = call("20261215-170000-ab12cd34");
    assert_eq!(first["isError"], json!(false));
    assert_eq!(first["content"][0]["text"], json!("Do the review"));
    assert!(!inbox.join("20261215-170000-ab12cd34.md").exists());
    assert_eq!(call("20261215-170000-ab12cd34")["isError"], json!(true));
    // Another thread's inbox, or a path, is out of reach.
    assert_eq!(call("x")["isError"], json!(true));
    assert_eq!(call("../s2/x")["isError"], json!(true));
    assert!(profile.join("messages").join("s2").join("x.md").exists());
    std::fs::remove_dir_all(&profile).unwrap();
}

#[test]
fn has_the_task_tools_with_a_tasks_folder() {
    let mut never = |_: &[u8]| panic!("nothing is posted");
    assert_eq!(
        session_of("http://127.0.0.1:4100/hook/s%201/OpenThread").as_deref(),
        Some("s 1")
    );
    let dir = std::env::temp_dir().join(format!("reframe-thread-tasks-{}", std::process::id()));
    let tasks = Tasks {
        dir: dir.clone(),
        session_id: "s1".into(),
    };
    let init = answer(&rpc("initialize", json!({})), Some(&tasks), &mut never).unwrap();
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("schedule_task"));
    assert!(init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("message_thread"));
    // Messaging other threads is told without a tasks folder too.
    let bare = answer(&rpc("initialize", json!({})), None, &mut never).unwrap();
    assert_eq!(bare["result"]["instructions"], MESSAGING);
    let list = answer(&rpc("tools/list", json!({})), Some(&tasks), &mut never).unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 20);
    let facts = tools.iter().find(|tool| tool["name"] == "thread_facts").unwrap();
    assert!(facts["description"].as_str().unwrap().chars().count() <= 400);
    let stage = tools.iter().find(|tool| tool["name"] == "update_stage").unwrap();
    assert!(stage["description"].as_str().unwrap().chars().count() <= 1200);
    let open_desc = tools.iter().find(|t| t["name"] == "open_thread").unwrap()["description"]
        .as_str()
        .unwrap();
    let worker_desc = tools.iter().find(|t| t["name"] == "request_worker").unwrap()["description"]
        .as_str()
        .unwrap();
    assert!(
        worker_desc.chars().count() <= 900,
        "request_worker description too long: {}",
        worker_desc.chars().count()
    );
    assert!(
        open_desc.chars().count() + worker_desc.chars().count() <= 1655,
        "combined descriptions too long: {}",
        open_desc.chars().count() + worker_desc.chars().count()
    );
    let call = rpc(
        "tools/call",
        json!({ "name": "schedule_task", "arguments": { "name": "Daily", "prompt": "p", "rrule": "FREQ=DAILY" } }),
    );
    assert_eq!(
        answer(&call, Some(&tasks), &mut never).unwrap()["result"]["isError"],
        false
    );
    let made = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    assert!(made.join(tasks::FILE).exists());
    assert_eq!(answer(&call, None, &mut never).unwrap()["result"]["isError"], true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refuses_what_reframe_could_not_open() {
    let mut never = |_: &[u8]| panic!("nothing is posted");
    for arguments in [
        json!({ "prompt": "x", "provider": "openai", "reason": "owner" }),
        json!({ "name": "a", "prompt": " ", "provider": "openai", "reason": "owner" }),
        json!({ "name": "a", "prompt": "x", "reason": "owner" }),
        json!({ "name": "a", "prompt": "x", "provider": "mistral", "reason": "owner" }),
        json!({ "name": "a", "prompt": "x", "provider": "openai" }),
        json!({ "name": "a", "prompt": "x", "provider": "openai", "reason": "worker" }),
    ] {
        let call = rpc("tools/call", json!({ "name": "open_thread", "arguments": arguments }));
        let res = answer(&call, None, &mut never).unwrap();
        assert_eq!(res["result"]["isError"], true);
    }
    let no_reason = answer(
        &rpc(
            "tools/call",
            json!({ "name": "open_thread", "arguments": { "name": "a", "prompt": "x", "provider": "openai" } }),
        ),
        None,
        &mut never,
    )
    .unwrap();
    assert!(no_reason["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("request_worker"));
}

#[test]
fn names_and_checks_the_models_of_models_json() {
    let catalog = catalog_from(
        r#"{"gemini":["gemini-4-neon-high","gemini-4-neon-xhigh","gemini-4-carbon-low","gemini-pro-orchestrator-neon","claude-opus-5-5-high"],
            "openai":["gpt-6.1-sol","gpt-6.1-terra","text-embedding-3"],"checkedAt":"2026-12-05T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(catalog.gemini, ["gemini-4-neon", "gemini-4-carbon"]);
    let text = model_description(Some(&catalog));
    assert!(text.contains("For gemini: gemini-4-neon or gemini-4-carbon, with"));
    assert!(text.contains("explicitly: gpt-6.1-sol or gpt-6.1-terra, each"));
    // Unknown (no file, invalid JSON or empty lists): the static names, and nothing is refused.
    assert!(catalog_from("not json").is_none());
    let empty = catalog_from("{}").unwrap();
    assert!(model_description(Some(&empty)).contains("gemini-4-neon, gemini-4-carbon or gemini-4-hydrogen"));
    assert_eq!(model_description(None), model_description(Some(&empty)));
    assert_eq!(refusal(Some(&empty), "gemini", Some("gemini-4-argon")), None);
    assert_eq!(refusal(None, "gemini", Some("gemini-4-argon")), None);
    assert_eq!(refusal(Some(&catalog), "gemini", Some("gemini-4-neon-xhigh")), None);
    assert_eq!(refusal(Some(&catalog), "openai", Some("gpt-6.1-sol-fast")), None);
    assert_eq!(refusal(Some(&catalog), "openai", None), None);
    // Any listed id runs as -fast, a listed Daybreak one too; Daybreak and Ultrafast only where listed.
    let listed = catalog_from(r#"{"openai":["gpt-6.1-sol","gpt-6.1-sol-daybreak","gpt-6.2-sol","o3"]}"#).unwrap();
    for (model, runs) in [
        ("gpt-6.1-sol-daybreak", true),
        ("gpt-6.1-sol-daybreak-fast", true),
        ("gpt-6.1-sol-fast-daybreak", true),
        ("gpt-6.2-sol-daybreak", false),
        ("gpt-6.2-sol-ultrafast", false),
        ("gpt-6.2-sol-fast-fast", false),
        ("o3-fast", true),
        ("gpt-6.2-sol-FAST", false),
    ] {
        assert_eq!(refusal(Some(&listed), "openai", Some(model)).is_none(), runs, "{model}");
    }
    assert_eq!(
        refusal(Some(&catalog), "gemini", Some("gemini-4-argon")).as_deref(),
        Some("gemini-4-argon is not available. Available Gemini models: gemini-4-neon, gemini-4-carbon.")
    );
    assert_eq!(
        refusal(Some(&catalog), "openai", Some("gpt-9")).as_deref(),
        Some("gpt-9 is not available. Available OpenAI models: gpt-6.1-sol, gpt-6.1-terra.")
    );
    // open_thread answers the refusal itself, posting nothing.
    let root = std::env::temp_dir().join(format!("reframe-models-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("models.json"),
        r#"{"gemini":["gemini-4-neon-high"],"openai":[]}"#,
    )
    .unwrap();
    let tasks = Tasks {
        dir: root.join("tasks"),
        session_id: "s1".into(),
    };
    let mut never = |_: &[u8]| panic!("nothing is posted");
    let call = rpc(
        "tools/call",
        json!({ "name": "open_thread", "arguments": { "name": "G", "prompt": "x", "provider": "gemini", "reason": "owner", "model": "gemini-3.8-flash" } }),
    );
    let result = answer(&call, Some(&tasks), &mut never).unwrap();
    assert_eq!(result["result"]["isError"], true);
    assert!(result["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Available Gemini models: gemini-4-neon."));
    std::fs::remove_dir_all(&root).unwrap();
}
