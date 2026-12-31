use super::*;
use crate::workspace_history::run_history_command;
use std::{fs, io::Write};

fn fixture(messages: &[Value]) -> (tempfile::TempDir, Uuid) {
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let mut file = fs::File::create(root.path().join(format!("{id}.jsonl"))).unwrap();
    let mut parent = None;
    for (i, message) in messages.iter().enumerate() {
        let uuid = Uuid::new_v4().to_string();
        let row = json!({"sessionId": id.to_string(), "uuid": uuid, "parentUuid": parent, "agentProvider": "chatgpt",
            "cwd": root.path(), "type": message["role"], "message": message,
            "timestamp": if i == 0 { "2026-01-01T10:00:00Z" } else { "2026-01-01T10:00:03Z" }});
        writeln!(file, "{row}").unwrap();
        parent = Some(uuid);
    }
    (root, id)
}

#[test]
fn slash_and_history_page_one_large_escaped_unicode_message_without_loss() {
    let body = format!("start {}", "\0\u{001b}\n\\\"aé水🎈".repeat(5000));
    assert!(body.len() > 70 * 1024);
    let (root, id) = fixture(&[json!({"role": "user", "content": body})]);
    let run = |query: &ReplayQuery| {
        replay_page(
            root.path(),
            root.path(),
            id,
            HistoryScope::CurrentWorkspace,
            query,
            &AtomicBool::new(false),
        )
    };
    let first = run(&ReplayQuery::default()).unwrap();
    assert_eq!(first["steps"][0]["step"], 1);
    let revision = first["revision"].as_str().unwrap();
    let mut query = ReplayQuery {
        step: Some(1),
        revision: Some(revision.into()),
        ..Default::default()
    };
    let slash = run_history_command(
        root.path(),
        root.path(),
        &format!("replay {id} --current --revision {revision} --step 1"),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(slash.json, run(&query).unwrap());
    let mut restored = String::new();
    for _ in 0..20 {
        let page = run(&query).unwrap();
        let event = json!({"kind": "history", "requestId": 42, "action": "command", "result": {"kind": "command", "text": "", "data": page}, "error": null});
        assert!(serde_json::to_vec(&event).unwrap().len() < 64 * 1024);
        let detail = &page["detail"];
        assert_eq!(detail["offset"], restored.len());
        assert_eq!(detail["encoding"], "text");
        restored.push_str(detail["text"].as_str().unwrap());
        query.cursor = page["nextCursor"].as_str().map(str::to_owned);
        if query.cursor.is_none() {
            assert_eq!(detail["complete"], true);
            break;
        }
    }
    assert!(query.cursor.is_none());
    assert_eq!(restored, body);
    let path = root.path().join(format!("{id}.jsonl"));
    let changed = fs::read_to_string(&path).unwrap().replacen("start ", "begin ", 1);
    fs::write(path, changed).unwrap();
    assert!(run(&query).is_err());
}

#[test]
fn recent_and_all_retain_ordered_tool_outcomes_and_do_not_invent_metadata() {
    let call = |id| {
        json!({"role": "assistant", "content": [{"type": "tool_use", "name": "Write", "id": id,
        "input": {"file_path": "example.txt", "content": "fixture"}}]})
    };
    let written = format!("written {}", "水🎈\"\n".repeat(3000));
    let mut messages = vec![
        call("first"),
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"first","content":"did not write","is_error":true}]}),
        call("second"),
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"second","content":written,"is_error":false,
            "filesModified":["example.txt"],"durationMs":25}]}),
    ];
    messages.extend((0..55).map(|i| json!({"role": "user", "content": format!("message {i}")})));
    let (root, id) = fixture(&messages);
    let run = |query: &ReplayQuery| {
        replay_page(
            root.path(),
            root.path(),
            id,
            HistoryScope::CurrentWorkspace,
            query,
            &AtomicBool::new(false),
        )
    };
    let recent = run(&ReplayQuery::default()).unwrap();
    assert_eq!(recent["steps"][0]["step"], 38);
    assert_eq!(recent["steps"].as_array().unwrap().len(), 20);
    assert_eq!(
        recent["summary"],
        json!({"totalSteps": 57, "userRequests": 55, "toolCalls": 2,
        "retryAttempts": 0, "repeatedAttempts": 1, "durationMs": 3000})
    );
    let mut query = ReplayQuery {
        view: ReplayView::All,
        revision: recent["revision"].as_str().map(str::to_owned),
        ..Default::default()
    };
    let all = run(&query).unwrap();
    assert_eq!(all["steps"][0]["resultStatus"], "error");
    assert!(all["steps"][0]["durationMs"].is_null());
    assert!(all["steps"][0]["filesModified"].is_null());
    assert_eq!(all["steps"][1]["repeatedAttemptNumber"], 2);
    assert_eq!(all["steps"][1]["resultStatus"], "success");
    assert_eq!(all["steps"][1]["durationMs"], 25);
    assert_eq!(all["steps"][1]["filesModified"], json!(["example.txt"]));
    query.cursor = all["nextCursor"].as_str().map(str::to_owned);
    assert!(query.cursor.is_some());
    let next = run(&query).unwrap();
    let ordinals: Vec<_> = [&all, &next]
        .into_iter()
        .flat_map(|p| p["steps"].as_array().unwrap())
        .map(|r| r["step"].as_u64().unwrap())
        .collect();
    assert_eq!(ordinals, (1..=57).collect::<Vec<_>>());
    query.step = Some(2);
    assert!(run(&query).is_err());
    query.cursor = None;
    let input = run(&query).unwrap();
    assert_eq!(input["detail"]["field"], "toolUse");
    query.cursor = input["nextCursor"].as_str().map(str::to_owned);
    let mut result_json = String::new();
    for _ in 0..10 {
        let output = run(&query).unwrap();
        assert_eq!(output["detail"]["field"], "toolResult");
        assert_eq!(output["detail"]["offset"], result_json.len());
        result_json.push_str(output["detail"]["text"].as_str().unwrap());
        query.cursor = output["nextCursor"].as_str().map(str::to_owned);
        if query.cursor.is_none() {
            break;
        }
    }
    assert!(query.cursor.is_none());
    let result: Value = serde_json::from_str(&result_json).unwrap();
    assert_eq!(result["content"], written);
}
