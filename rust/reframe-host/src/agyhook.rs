//! The agy hook relay: `reframe-host --agy-hook <hook url base> <token> <event>`, the command of the hooks a Gemini
//! thread's Antigravity CLI runs (reframe-services' spawn_plan writes them into the session's `.agents/hooks.json`).
//! agy gives it the hook's input (JSON on standard input: conversationId, transcriptPath, cwd, ...). The events the
//! session's status follows are posted to the host's hook server as Claude Code's hooks post them (`session_id`,
//! `transcript_path`, `cwd`): SessionStart names the conversation, PreInvocation (a model call) is a turn going on,
//! Stop its end, which the host may answer with one stage reminder: agy's `continue`, with the reason. Otherwise agy is
//! answered with an empty object (nothing to change) and exit 0, whatever happened: the relay
//! never holds agy up (the post takes two seconds at most). PreToolUse (run_command, delete_directory and the file
//! tools) is put to the host's delete guard (deleteguard.rs) as Claude Code's, and its deny is agy's `deny`. agy
//! requires a decision from a PreToolUse hook and takes an answer without one for a deny, so anything else is `allow`
//! when the thread skips permissions (the hook's fourth argument, `allow`) and `ask` (agy's own permission flow)
//! otherwise.

use std::io::Read;

use serde_json::{json, Value};

const MAX_INPUT: u64 = 4 * 1024 * 1024;

/// The host's event for an agy hook event, with its body; None: nothing to tell.
pub fn translate(event: &str, input: &Value) -> Option<(&'static str, Value)> {
    let host_event = match event {
        "SessionStart" => "SessionStart",
        "PreInvocation" => "UserPromptSubmit",
        "Stop" => "Stop",
        _ => return None,
    };
    let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
    let mut body = json!({
        "session_id": text("conversationId"),
        "transcript_path": text("transcriptPath"),
        "cwd": text("cwd"),
        "model": text("modelName"),
        "hook_event_name": host_event,
        "reframe_agy": true,
    });
    // A Stop while agy's background tasks go on (not fully idle): its turn ended at its prompt, which takes a message,
    // but the work is not done yet (reframe-sessions: idle with background work, no `done`).
    if host_event == "Stop" && input.get("fullyIdle").and_then(Value::as_bool) == Some(false) {
        body["background"] = json!(true);
    }
    // A turn that ended in an error (a model call Google's server refused): the shell has the thread go on, or tells
    // whoever waits for it.
    if host_event == "Stop" {
        // Why it ended: only a turn that came to its own end gets a stage reminder (stage/reminder.rs).
        if !text("terminationReason").is_empty() {
            body["termination"] = json!(text("terminationReason"));
        }
        let error = match input.get("error") {
            Some(Value::String(text)) => text.trim().to_string(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        if !error.is_empty() && error != "{}" {
            body["error"] = json!(error);
        }
    }
    Some((host_event, body))
}

/// A conversation agy started for its own work (a subagent: image generation, edits), not the thread's: its transcript
/// opens with a system message from `sender=<its parent's id>`. Its hooks run in the thread's agy too, but its turns are
/// not the thread's. Only the first line is read; a transcript not there yet is the thread's.
fn is_subagent(input: &Value) -> bool {
    use std::io::BufRead;
    let Some(path) = input
        .get("transcriptPath")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
    else {
        return false;
    };
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut first = String::new();
    let _ = std::io::BufReader::new(file.take(MAX_INPUT)).read_line(&mut first);
    first.contains("\"SYSTEM_MESSAGE\"") && first.contains("sender=")
}

/// agy's PreToolUse as Claude Code's, for the host's delete guard (deleteguard.rs): run_command is a Bash call,
/// delete_directory an `rm -rf` of each path it is given, a file tool with a TargetFile a Write. None: not checked.
pub fn guard_payload(input: &Value) -> Option<Value> {
    let call = input.get("toolCall")?;
    let args = call.get("args").cloned().unwrap_or(Value::Null);
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let cwd = text("Cwd")
        .or_else(|| input.get("cwd").and_then(Value::as_str))
        .unwrap_or("");
    let (tool, tool_input) = match call.get("name")?.as_str()? {
        "run_command" => ("Bash", json!({ "command": text("CommandLine")? })),
        "delete_directory" => {
            let paths: Vec<String> = args
                .as_object()?
                .values()
                .filter_map(Value::as_str)
                .filter(|p| p.contains(['/', '\\']))
                .map(|p| format!("rm -rf \"{p}\""))
                .collect();
            ("Bash", json!({ "command": paths.join(" && ") }))
        }
        _ => ("Write", json!({ "file_path": text("TargetFile")? })),
    };
    Some(json!({ "tool_name": tool, "tool_input": tool_input, "cwd": cwd, "reframe_agy": true }))
}

/// agy's PreToolUse answer for the host's: a deny is agy's `deny`; anything else is `fallback` (allow or ask).
pub fn guard_answer(host: &Value, fallback: &str) -> Value {
    let output = &host["hookSpecificOutput"];
    if output["permissionDecision"] == "deny" {
        return json!({ "decision": "deny", "reason": output["permissionDecisionReason"] });
    }
    json!({ "decision": fallback })
}

/// The host's note(s) as agy takes them: put before the model call (one ephemeralMessage per item), or the reason to
/// go on instead of stopping.
fn recall_answer(event: &str, reply: &Value) -> Value {
    if event == "Stop" {
        return match reply
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(Value::as_str)
        {
            Some(note) => json!({"decision": "continue", "reason": note}),
            None => json!({}),
        };
    }
    if let Some(items) = reply
        .pointer("/hookSpecificOutput/additionalContexts")
        .and_then(Value::as_array)
    {
        let steps: Vec<Value> = items
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|note| json!({"ephemeralMessage": note}))
            .collect();
        if !steps.is_empty() {
            return json!({"injectSteps": steps});
        }
    }
    match reply
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
    {
        Some(note) => json!({"injectSteps": [{"ephemeralMessage": note}]}),
        None => json!({}),
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut input = Vec::new();
    let _ = std::io::stdin().take(MAX_INPUT).read_to_end(&mut input);
    let mut answer = json!({});
    if let [base, token, event, rest @ ..] = args {
        let parsed: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
        if event == "PreToolUse" {
            // Checked by the host's delete guard; if the host cannot be asked, the call goes through as before.
            let fallback = if rest.first().map(String::as_str) == Some("allow") {
                "allow"
            } else {
                "ask"
            };
            answer = json!({ "decision": fallback });
            if let Some(body) = guard_payload(&parsed) {
                let url = format!("{base}PreToolUse");
                if let Some(reply) = crate::statusline::post_for_answer(&url, token, body.to_string().as_bytes()) {
                    answer = guard_answer(&serde_json::from_str(&reply).unwrap_or(Value::Null), fallback);
                }
            }
        } else if let Some((host_event, body)) = translate(event, &parsed).filter(|_| !is_subagent(&parsed)) {
            let url = format!("{base}{host_event}");
            if matches!(event.as_str(), "SessionStart" | "PreInvocation" | "Stop") {
                if let Some(reply) = crate::statusline::post_for_answer(&url, token, body.to_string().as_bytes()) {
                    answer = recall_answer(event, &serde_json::from_str(&reply).unwrap_or(Value::Null));
                }
            } else {
                let _ = crate::statusline::post(&url, token, body.to_string().as_bytes());
            }
        }
    }
    println!("{answer}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use reframe_sessions::{Lookup, Notify, Status, Tracker};
    use std::path::Path;

    #[test]
    fn gemini_recall_translates_only_the_stage_note() {
        let payload = json!({"hookSpecificOutput":{"additionalContext":"Stage: synthetic"}});
        assert_eq!(
            recall_answer("PreInvocation", &payload),
            json!({"injectSteps":[{"ephemeralMessage":"Stage: synthetic"}]})
        );
        let multi = json!({"hookSpecificOutput":{"additionalContexts":["Stage: synthetic","Facts: synthetic"]}});
        assert_eq!(
            recall_answer("PreInvocation", &multi),
            json!({"injectSteps":[{"ephemeralMessage":"Stage: synthetic"},{"ephemeralMessage":"Facts: synthetic"}]})
        );
        assert_eq!(
            recall_answer("SessionStart", &multi),
            json!({"injectSteps":[{"ephemeralMessage":"Stage: synthetic"},{"ephemeralMessage":"Facts: synthetic"}]})
        );
        assert_eq!(
            recall_answer("Stop", &payload),
            json!({"decision":"continue","reason":"Stage: synthetic"})
        );
        for event in ["PreInvocation", "Stop"] {
            assert_eq!(recall_answer(event, &json!({})), json!({}));
        }
        let ended = json!({"fullyIdle":true,"terminationReason":"USER_CANCELED"});
        assert_eq!(translate("Stop", &ended).unwrap().1["termination"], "USER_CANCELED");
    }

    const AGY_FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/formats/agy");
    const CONVERSATION: &str = "33333333-3333-4333-8333-333333333333";

    fn fixture_hook(file: &str) -> Value {
        let path = Path::new(AGY_FIXTURES).join("hooks").join(file);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn agy_hook_fixtures_map_conversation_to_idle_busy_background_and_done() {
        let mut tracker = Tracker::new(
            Lookup::Agy {
                conversation_id: "".into(),
            },
            1,
            0.0,
            None,
        );
        for (file, event, expected_event, status, background, notify) in [
            (
                "SessionStart.json",
                "SessionStart",
                "SessionStart",
                Status::Idle,
                false,
                None,
            ),
            (
                "PreInvocation.json",
                "PreInvocation",
                "UserPromptSubmit",
                Status::Busy,
                false,
                None,
            ),
            ("Stop-background.json", "Stop", "Stop", Status::Idle, true, None),
            ("Stop.json", "Stop", "Stop", Status::Idle, false, Some(Notify::Done)),
        ] {
            let (mapped, body) = translate(event, &fixture_hook(file)).unwrap();
            assert_eq!(mapped, expected_event, "{file}");
            assert_eq!(body["hook_event_name"], expected_event, "{file}");
            assert_eq!(body["session_id"], CONVERSATION, "{file}: conversationId");
            assert_eq!(body["cwd"], "C:/Users/user/project", "{file}: cwd");
            assert_eq!(body["model"], "gemini-example-high", "{file}: modelName");
            assert_eq!(
                body["transcript_path"],
                format!("C:/Users/user/.gemini/antigravity-cli/brain/{CONVERSATION}/.system_generated/logs/transcript_full.jsonl"),
                "{file}: transcriptPath"
            );
            assert!(body.get("error").is_none(), "{file}");
            assert_eq!(
                body.get("background"),
                background.then(|| json!(true)).as_ref(),
                "{file}: fullyIdle"
            );
            let update = tracker.hook(mapped, &body).unwrap();
            assert_eq!(update.claude_session_id.as_deref(), Some(CONVERSATION), "{file}");
            assert_eq!(
                (update.status, update.background, update.notify),
                (status, background, notify),
                "{file}"
            );
        }
    }

    #[test]
    fn agy_stop_error_fixture_preserves_the_error_for_the_shell() {
        let (event, body) = translate("Stop", &fixture_hook("Stop-error.json")).unwrap();
        assert_eq!(event, "Stop");
        assert_eq!(body["error"], "The sample model refused this request.");
    }

    #[test]
    fn agy_pre_tool_use_fixture_translates_the_tool_command_and_cwd() {
        assert_eq!(
            guard_payload(&fixture_hook("PreToolUse.json")).unwrap(),
            json!({ "tool_name": "Bash", "tool_input": { "command": "echo sample" }, "cwd": "C:/Users/user/project/examples", "reframe_agy": true })
        );
    }

    #[test]
    fn agy_sub_conversation_fixture_is_filtered_by_its_first_line() {
        let mut input = fixture_hook("SessionStart.json");
        let file = Path::new(AGY_FIXTURES)
            .join("brain/44444444-4444-4444-8444-444444444444/.system_generated/logs/transcript_full.jsonl");
        assert!(file.is_file(), "missing fixture: {}", file.display());
        input["transcriptPath"] = json!(file.to_string_lossy());
        assert!(is_subagent(&input));
    }

    #[test]
    fn agy_hooks_become_the_status_events() {
        let input = json!({ "conversationId": "c1", "transcriptPath": "C:/b/c1/t.jsonl", "cwd": "D:/p", "modelName": "gemini-4-neon-high" });
        let (event, body) = translate("SessionStart", &input).unwrap();
        assert_eq!(event, "SessionStart");
        assert_eq!(
            body,
            json!({ "session_id": "c1", "transcript_path": "C:/b/c1/t.jsonl", "cwd": "D:/p",
                "model": "gemini-4-neon-high", "hook_event_name": "SessionStart", "reframe_agy": true })
        );
        assert_eq!(translate("PreInvocation", &input).unwrap().0, "UserPromptSubmit");
        assert_eq!(translate("Stop", &json!({ "fullyIdle": true })).unwrap().0, "Stop");
        assert_eq!(translate("Stop", &json!({})).unwrap().0, "Stop");
        assert!(translate("Stop", &json!({ "fullyIdle": true }))
            .unwrap()
            .1
            .get("background")
            .is_none());
        let (event, body) = translate("Stop", &json!({ "fullyIdle": false })).unwrap();
        assert_eq!((event, &body["background"]), ("Stop", &json!(true)));
        assert!(translate("PreToolUse", &input).is_none());
        let (_, failed) = translate("Stop", &json!({ "fullyIdle": false, "error": "NOT_FOUND (code 404)" })).unwrap();
        assert_eq!(failed["error"], "NOT_FOUND (code 404)");
        assert!(translate("Stop", &json!({ "error": "" }))
            .unwrap()
            .1
            .get("error")
            .is_none());
    }

    #[test]
    fn a_subagents_hooks_are_not_the_threads() {
        let dir = std::env::temp_dir().join(format!("reframe-agyhook-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sub = dir.join("sub.jsonl");
        std::fs::write(
            &sub,
            "{\"type\":\"SYSTEM_MESSAGE\",\"content\":\"[Message] sender=0c9dd5e1-7e58-4747-ba6d-40895e3db25c\"}
{}
",
        )
        .unwrap();
        let own = dir.join("own.jsonl");
        std::fs::write(
            &own,
            "{\"type\":\"USER_INPUT\",\"content\":\"hi\"}
",
        )
        .unwrap();
        assert!(is_subagent(&json!({ "transcriptPath": sub.to_string_lossy() })));
        assert!(!is_subagent(&json!({ "transcriptPath": own.to_string_lossy() })));
        assert!(!is_subagent(
            &json!({ "transcriptPath": dir.join("missing.jsonl").to_string_lossy() })
        ));
        assert!(!is_subagent(&json!({})));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_tool_use_goes_to_the_delete_guard() {
        let run = json!({ "toolCall": { "name": "run_command", "args": { "CommandLine": "rm -rf x", "Cwd": "D:/p" } }, "cwd": "D:/q" });
        assert_eq!(
            guard_payload(&run).unwrap(),
            json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf x" }, "cwd": "D:/p", "reframe_agy": true })
        );
        let delete = json!({ "toolCall": { "name": "delete_directory", "args": { "DirectoryPath": r"D:\Tools\x" } }, "cwd": "D:/q" });
        assert_eq!(
            guard_payload(&delete).unwrap()["tool_input"]["command"],
            json!(r#"rm -rf "D:\Tools\x""#)
        );
        let write = json!({ "toolCall": { "name": "write_to_file", "args": { "TargetFile": "E:/Temp/a/b.txt" } } });
        assert_eq!(
            guard_payload(&write).unwrap()["tool_input"]["file_path"],
            json!("E:/Temp/a/b.txt")
        );
        assert!(guard_payload(&json!({ "toolCall": { "name": "view_file", "args": {} } })).is_none());
        let deny = crate::deleteguard::deny_answer("no");
        assert_eq!(
            guard_answer(&deny, "allow"),
            json!({ "decision": "deny", "reason": "no" })
        );
        // agy takes an answer without a decision for a deny: what the guard lets through is said.
        assert_eq!(guard_answer(&json!({}), "allow"), json!({ "decision": "allow" }));
        assert_eq!(guard_answer(&Value::Null, "ask"), json!({ "decision": "ask" }));
    }
}
