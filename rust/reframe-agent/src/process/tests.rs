use super::*;

/// The complete reply of one tool call without arguments, as JSON text.
pub(super) fn tool_text(ext: &mut Extensions, name: &str) -> Result<String> {
    let cancel = AtomicBool::new(false);
    let reply = ext
        .call_tool(name, &json!({}), &cancel)
        .map_err(CallError::into_string)?;
    let value = reply.raw().value(OUTPUT as u64).map_err(RpcError::into_string)?;
    Ok(value.to_string())
}

#[test]
fn review_reason_is_bounded_and_only_comes_from_ask() {
    let mut out = HookOutput::default();
    for (decision, reason) in [
        ("ask", format!("Check\n\u{200e}{}", "x".repeat(600))),
        ("allow", "ignored".into()),
    ] {
        let response = json!({"hookSpecificOutput":{"permissionDecision":decision,"permissionDecisionReason":reason}});
        hook_decision("PreToolUse", &response.to_string(), &mut out).unwrap();
    }
    assert!(out.ask);
    let reason = out.ask_reason.unwrap();
    assert!(reason.starts_with("Check  "));
    assert_eq!(reason.len(), 512);
}
#[test]
fn hook_policy_fails_closed() {
    for output in [
        "",
        "{}",
        r#"{"continue":true}"#,
        r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#,
    ] {
        assert!(
            hook_decision("PreToolUse", output, &mut HookOutput::default()).is_ok(),
            "{output}"
        );
    }
    for output in [
        "not JSON",
        "null",
        r#"{"continue":false}"#,
        r#"{"decision":"block"}"#,
        r#"{"async":true}"#,
        r#"{"hookSpecificOutput":{"permissionDecision":"unknown"}}"#,
        r#"{"hookSpecificOutput":{"permissionDecision":"allow","updatedInput":{}}}"#,
    ] {
        assert!(
            hook_decision("PreToolUse", output, &mut HookOutput::default()).is_err(),
            "{output}"
        );
    }
}

#[test]
fn hook_config_rejects_unsupported_matchers_and_actions() {
    for (matcher, action) in [
        ("Bash|PowerShell", "command"),
        (".*", "command"),
        ("B.*", "command"),
        ("[", "command"),
        ("Bash", "http"),
    ] {
        let config = json!({"hooks":{"PreToolUse":[{"matcher":matcher,"hooks":[{"type":action,"command":"true"}]}]}});
        assert_eq!(hook_list(&config).is_ok(), (matcher != "[") && action == "command");
    }
}

#[test]
fn request_bound() {
    assert!(message_bytes(&json!("X".repeat(INPUT - 2))).is_ok());
    assert!(message_bytes(&json!("X".repeat(INPUT))).is_err());
}
