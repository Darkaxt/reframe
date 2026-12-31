//! Local stage commands shared by the host and recovery console; never model dispatch.
use super::*;
use crate::{resource_dispatch, Ui};
use serde_json::json;

const TOOL: &str = "update_stage";
const USAGE: &str = "Use /stage status or /stage update <JSON>. Repository is taken from the active checkout.";
const MAX_COMMAND: usize = 60_000;

impl Session {
    /// Validate the local update syntax before the caller opens policy/hook setup.
    /// No history, Git, hook, approval or writer operation takes place here.
    pub fn validate_stage_update(prompt: &str) -> Result<(), String> {
        let raw = stage_args(prompt).and_then(update_args).ok_or(USAGE)?;
        parse_update(raw).map(|_| ())
    }

    /// Call only from the client's original input path. Never from a model response, queued
    /// agent instruction, replay, expanded skill or tool output. Passive status is local-only.
    pub fn stage_command(
        &mut self,
        prompt: &str,
        stage: Option<&StageSession>,
        host: &dyn HostServices,
        ui: &mut dyn Ui,
    ) -> Result<Option<String>, String> {
        let Some(args) = stage_args(prompt) else {
            return Ok(None);
        };
        if matches!(args, "" | "status") {
            return self.stage_status(stage, host).map(Some);
        }
        let raw = update_args(args).ok_or(USAGE)?;
        if !resource_dispatch::attended(ui) {
            return Err(
                "Send /stage update as your own message in an interactive session; nothing was run or queued".into(),
            );
        }
        let stage = stage.ok_or("This conversation has no original stage writer lease; nothing was run or queued")?;
        if !self.configured || !self.settings_current() {
            return Err("The session's trusted settings and hooks must be current before updating its stage".into());
        }
        self.hook_interrupted = false;
        self.active()?;
        if self.needs_recovery || self.history.broken {
            return Err("Inspect the interrupted conversation before updating its stage".into());
        }
        let mut input = parse_update(raw)?;
        let checkout = stage_checkout(self)?;
        let checkout_id = directory_identity(&checkout)?;
        let repository =
            reframe_stage::repository(&checkout).ok_or("The active checkout has no verified GitHub origin")?;
        let snapshot = stage.inspect(self, host)?;
        let selected = snapshot
            .as_ref()
            .map(|value| value.record().issue.as_str())
            .filter(|issue| !issue.is_empty());
        let issue = target_issue(&input, selected, &repository)?;
        // Pin the reviewed target, including when the user omitted it. Do not send a checked-out
        // path as `repository`: that bypasses the engine's active-session checkout validation.
        input["issue"] = json!(issue);
        reframe_stage::validate_request(&input)?;
        let mut payload = json!({"tool_name":TOOL,"tool_input":input,"tool_use_id":Uuid::new_v4().to_string()});
        self.authorize(TOOL, &input, &mut payload, None, ui)?;
        let now = stage_checkout(self)?;
        if !self.settings_current()
            || !same_identity(&checkout_id, &directory_identity(&now)?)
            || !reframe_stage::repository(&now).is_some_and(|origin| origin.eq_ignore_ascii_case(&repository))
        {
            return Err("Settings or checkout changed during approval; no stage operation was sent".into());
        }
        self.active()?;
        let result = stage.call(self, &input, host).map(Value::String);
        self.after_tool(TOOL, payload, result, None)
            .map(|value| Some(value.as_str().unwrap_or_default().to_owned()))
    }

    /// Purely local stage status for an unconfigured or prepared session.
    pub fn stage_status(&self, stage: Option<&StageSession>, host: &dyn HostServices) -> Result<String, String> {
        let status = self.worktree_status();
        let recovery = status["recovery"].as_str();
        let checkout = if status["state"] == "active" {
            status["path"].as_str().unwrap_or("unavailable").to_owned()
        } else {
            self.history.launch_root().display().to_string()
        };
        let mut text = if let Some(reason) = recovery {
            format!("Stage checkout is unverified: {reason}")
        } else {
            format!("Session checkout (recorded): {checkout}")
        };
        text.push_str("\nCurrent branch: unobserved (passive status)");
        if recovery.is_none() && status["state"] == "active" {
            if let Some(branch) = status["branch"].as_str().filter(|branch| !branch.is_empty()) {
                text.push_str(&format!(" · recorded worktree branch: {branch}"));
            }
        }
        let Some(stage) = stage else {
            text.push_str("\nNo verified original stage binding for this conversation. No update was attempted.");
            return Ok(text);
        };
        if let Some(snapshot) = stage.inspect(self, host)? {
            let entry = snapshot.record();
            let label = if entry.branch.is_empty() {
                "unknown"
            } else {
                &entry.branch
            };
            text.push_str(&format!(
                "\nCached stage: {} · cached checkout: {} · cached branch: {label}\nPending updates: {}.",
                entry.issue,
                entry.checkout.display(),
                entry.pending.len()
            ));
            if !entry.last_error.is_empty() {
                text.push_str("\nAn earlier update notice is waiting; status did not consume it.");
            }
        } else {
            text.push_str("\nNo stage is selected in the local cache.");
        }
        text.push_str("\nLocal cache only; no GitHub request or queue delivery. Updates require your explicit approval in the current checkout.");
        Ok(text)
    }
}

fn stage_args(prompt: &str) -> Option<&str> {
    prompt
        .trim()
        .strip_prefix("/stage")
        .filter(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        .map(str::trim)
}

fn update_args(args: &str) -> Option<&str> {
    args.strip_prefix("update")
        .filter(|tail| tail.starts_with(char::is_whitespace))
        .map(str::trim)
}

fn parse_update(raw: &str) -> Result<Value, String> {
    if raw.len() > MAX_COMMAND {
        return Err("Stage update JSON is too large".into());
    }
    let input: Value = serde_json::from_str(raw).map_err(|e| format!("Expected stage update JSON: {e}"))?;
    let fields = input.as_object().ok_or("Expected a stage update JSON object")?;
    if fields.contains_key("repository") {
        return Err("The stage repository comes from the active checkout; omit repository".into());
    }
    if fields.get("take_over") == Some(&Value::Bool(true))
        && fields
            .get("issue")
            .and_then(Value::as_str)
            .is_none_or(|issue| issue.trim().is_empty())
    {
        return Err("take_over requires an explicit issue in the same update".into());
    }
    // Leave the actual field types, limits and meaning to the shared stage engine. Only refuse
    // pure reads: even that engine's ordinary reads may drain previously committed receipts.
    let updates = ["next", "remaining", "done", "waiting_for", "decision", "status"];
    if !updates.iter().any(|key| fields.get(*key).is_some_and(|v| !v.is_null()))
        && !fields
            .get("met")
            .and_then(Value::as_object)
            .is_some_and(|v| !v.is_empty())
        && fields.get("take_over") != Some(&Value::Bool(true))
        && fields.get("issue").and_then(Value::as_str).is_none()
    {
        return Err("Give an issue to select or a stage update; /stage status is the passive read".into());
    }
    reframe_stage::validate_request(&input)?;
    Ok(input)
}

fn target_issue(input: &Value, selected: Option<&str>, repository: &str) -> Result<String, String> {
    let issue = match input.get("issue") {
        Some(value) => value.as_str().ok_or("Stage issue must be text")?,
        None => selected.ok_or("No stage is selected; provide issue in the update")?,
    }
    .trim();
    let full = if !issue.is_empty() && issue.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("{repository}#{issue}")
    } else {
        issue.to_owned()
    };
    let name = reframe_stage::issue_name(&full).ok_or("Give a stage issue number or owner/repository#number")?;
    let (repo, _) = name.split_once('#').ok_or("Stage issue has no repository")?;
    if !repo.eq_ignore_ascii_case(repository) {
        return Err("The stage issue does not belong to the active checkout's repository".into());
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_aliases_show_unobserved_branch_without_consuming_preparation() {
        struct Fixture;
        impl Ui for Fixture {
            fn approve(&mut self, _: &str, _: &Value) -> bool {
                true
            }
            fn delta(&mut self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        impl HostServices for Fixture {
            fn read_threads(&self, _: &Path) -> Result<Vec<Value>, String> {
                panic!("unbound status must not read the roster")
            }
            fn stage_verdict(&self, _: &Path, _: &Path) -> Option<String> {
                panic!("passive status must not read audit")
            }
            fn stage_task(&self, _: &Path, _: &str, _: &str, _: &str) -> Option<String> {
                panic!("passive status must not read tasks")
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", Uuid::new_v4()));
        let config = root.join("stage-passive.json");
        let server = include_str!("../../tests/resources.ps1");
        std::fs::write(&config, json!({"mcpServers":{"fixture":{"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",server]}}}).to_string()).unwrap();
        let provider = crate::Provider::new("chatgpt", "codexplan", None).unwrap();
        let mut session = Session::open(root, &path, false, provider, std::sync::Arc::default()).unwrap();
        let mut life = crate::Lifecycle::new(false);
        life.console_input(
            &mut session,
            Some(&config),
            "/mcp prepare",
            &mut crate::Attachments::default(),
            &mut Fixture,
        )
        .unwrap();
        let first = session
            .stage_command("/stage", None, &Fixture, &mut Fixture)
            .unwrap()
            .unwrap();
        let second = session
            .stage_command("/stage status", None, &Fixture, &mut Fixture)
            .unwrap()
            .unwrap();
        assert_eq!(first, second);
        assert!(first.contains("Current branch: unobserved (passive status)"));
        assert!(!first.contains("recorded worktree branch:"));
        assert!(session.resources.is_prepared());
        life.cancel_console(&mut session, &mut Fixture);
    }

    #[test]
    fn commands_pin_the_reviewed_issue_and_refuse_checkout_overrides() {
        assert!(parse_update(r#"{"repository":null,"issue":"5"}"#).is_err());
        assert!(parse_update("{}").is_err());
        assert_eq!(
            target_issue(&json!({"issue":"005"}), None, "org/repo").unwrap(),
            "org/repo#5"
        );
        assert_eq!(
            target_issue(&json!({"next":"test"}), Some("org/repo#7"), "org/repo").unwrap(),
            "org/repo#7"
        );
        assert!(target_issue(&json!({"issue":"other/repo#7"}), None, "org/repo").is_err());
        assert!(target_issue(&json!({}), Some("old/repo#7"), "org/repo").is_err());
    }
}
