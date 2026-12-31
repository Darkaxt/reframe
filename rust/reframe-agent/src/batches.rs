//! Parent and read-only child tool batches share interaction and output boundaries.
use super::*;

/// The first text of a failed result, to recognize a repeated failure.
pub(super) fn failure_text(content: &Value) -> &str {
    content
        .as_str()
        .or_else(|| content[0]["text"].as_str())
        .unwrap_or_default()
}

impl Session {
    pub(super) fn child(&mut self, prompt: &str, input: &Value, ui: &mut dyn Ui) -> Result<String, String> {
        if input["run_in_background"] == true {
            return Err("Explore requires synchronous execution".into());
        }
        // Explore has its own read ledger and bounded transcript. Its stop hook
        // can read that transcript before the synchronous child returns.
        let id = uuid::Uuid::new_v4().to_string();
        let context = self.hook("SubagentStart", json!({"agent_id":id,"agent_type":"Explore"}))?;
        let dir = tempfile::tempdir_in(self.transcript.parent().ok_or("Missing session folder")?)
            .map_err(|e| e.to_string())?;
        let path = dir.path().join(format!("{id}.jsonl"));
        let mut history = History::open(&path, &self.root, &self.provider.name, false)?;
        history.append(&self.provider.name, Self::prompt_message(prompt, &context.context), "")?;
        for _ in 0..8 {
            let tools = self.explore_inventory(input, ui.interactive());
            let answer = self
                .query(&history.messages, &tools, ui, true)
                .map_err(provider::QueryError::message)?;
            history.append(&self.provider.name, answer.clone(), "")?;
            if answer["stop_reason"] == "end_turn" {
                let output = text(&answer);
                self.hook(
                    "SubagentStop",
                    json!({"agent_id":id,"agent_type":"Explore",
                    "agent_transcript_path":path,"stop_hook_active":false,"last_assistant_message":output.trim()}),
                )?;
                return Ok(output);
            }
            if answer["stop_reason"] != "tool_use" {
                return Err("Incomplete subagent response".into());
            }
            let results = self.results(&answer, &tools, ui, true)?;
            history.append(&self.provider.name, results, "")?;
        }
        Err("Subagent step limit".into())
    }
    pub(super) fn results(
        &mut self,
        answer: &Value,
        tools: &[Value],
        ui: &mut dyn Ui,
        child: bool,
    ) -> Result<Value, String> {
        let names = tools.iter().filter_map(|tool| tool["name"].as_str());
        let offered = child.then(|| names.map(str::to_owned).collect());
        // A child runs inside a batch of its parent.
        let outer = std::mem::replace(&mut self.child_tools, offered);
        let result = self.run_batch(answer, tools, ui, child);
        self.child_tools = outer;
        result
    }
    fn run_batch(&mut self, answer: &Value, tools: &[Value], ui: &mut dyn Ui, child: bool) -> Result<Value, String> {
        let calls: Vec<_> = answer["content"]
            .as_array()
            .ok_or("Missing response content")?
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .collect();
        if calls.is_empty() || calls.len() > 16 {
            return Err("Invalid tool batch size".into());
        }
        let mut results = vec![];
        let mut images = Attachments::default();
        let mut metadata = Value::Null;
        let mut text_left = 1024 * 1024usize;
        let mut reserved = calls.iter().filter(|c| c["name"] == "LSP").count() * 65536;
        self.interview_boundary = false;
        let initial_mode = self.history.plan.active;
        let mut worktree_boundary = false;
        for call in calls {
            let name = permissions::canonical_name(call["name"].as_str().ok_or("Missing tool name")?);
            let interactive = matches!(name, "AskUserQuestion" | "ExitPlanMode" | "EnterPlanMode");
            let external = resource_dispatch::external(name);
            // A server's own error is a result with content, unlike a call that has none.
            let mut reported = false;
            // An interview ends this batch. Later LSP calls can only emit short refusals.
            let result = if worktree_boundary {
                // The rest was written for one directory; after a refusal as well as a move it could hit the other.
                Err("Not run: a worktree call ended this batch. Review its result and the current directory, then request further actions".into())
            } else if self.history.plan.active != initial_mode || self.interview_boundary {
                Err("Review the interaction result before requesting further actions".into())
            } else if self.history.plan.more_questions && name != "AskUserQuestion" {
                Err("Ask the requested follow-up questions before doing work".into())
            } else if interactive && (!images.blocks.is_empty() || text_left < question::RESULT_BYTES) {
                self.interview_boundary = true;
                Err("Request the interview in a separate batch to preserve answers and images".into())
            } else if tools.iter().any(|s| s["name"] == name) || name == "Exec" && self.direct_refusal(child).is_some()
            {
                let id = call["id"].as_str().ok_or("Missing tool use ID")?;
                if external {
                    self.external(name, &call["input"], id, ui, child, &mut images.remaining())
                        .map(|(content, failed)| {
                            reported = failed;
                            content
                        })
                } else {
                    self.call(name, &call["input"], id, ui, child)
                }
            } else {
                Err("Unknown tool".into())
            };
            worktree_boundary |= workspace_transition::is_worktree(name);
            if let (true, Err(reason)) = (external, &result) {
                ui.status(json!({"kind":"resource_result","tool_use_id":call["id"],"tool":name,
                    "text":reason,"is_error":true}))?;
            }
            let mut error = result.is_err() || reported;
            let mut content = result.unwrap_or_else(Value::String);
            if self.interview_boundary {
                reserved = 0;
            }
            let attached = images.mark();
            if name == "Read" || interactive || external {
                if let Err(reason) = images.collect_read(&self.provider.name, &mut content) {
                    error = true;
                    content = Value::String(reason);
                }
            }
            if let Value::String(s) = &mut content {
                if !interactive && s.len() > 65536 {
                    let mut n = 65536;
                    while !s.is_char_boundary(n) {
                        n -= 1
                    }
                    s.truncate(n);
                    s.push_str("\n[truncated]");
                }
            }
            if call["name"] == "LSP" {
                reserved = reserved.saturating_sub(65536);
                Self::project_language(ui, &mut content, &mut metadata, &call["id"], child)?;
            }
            let size = content.to_string().len();
            if size > text_left.saturating_sub(reserved) {
                error = true;
                // Without its text the model could not tell what these images are.
                images.roll_back(attached);
                content = json!("[Output omitted: batch transcript limit; do not repeat side effects]");
            } else {
                text_left -= size;
            }
            results.push(json!({"type":"tool_result","tool_use_id":call["id"],"content":content,"is_error":error}));
        }
        results.extend(images.blocks);
        let mut message = json!({"role":"user","content":results});
        if !metadata.is_null() {
            message["agentLanguage"] = metadata;
        }
        Ok(message)
    }
}
