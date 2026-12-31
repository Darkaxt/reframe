//! Independent, advisory plan review. No deployment operations, tools or shared conversation.
use super::*;
use sha2::{Digest, Sha256};
mod settings;
#[cfg(test)]
mod tests;
mod transport;

pub trait ReviewSeat: Send {
    fn destination(&self) -> (&str, &str);
}
pub(super) fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn excluded(text: &str) -> bool {
    static ASSIGNMENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\b(?:sk-[a-z0-9_-]{8,}|(?:[\w-]*(?:api[_-]?key|password|token|secret|authorization))\s*["']?\s*[:=]|bearer\s+\S+)"#).unwrap()
    });
    let lower = text.to_ascii_lowercase();
    ASSIGNMENT.is_match(text)
        || [
            "-----begin ",
            "authorization:",
            "bearer ",
            ".ssh/",
            ".npmrc",
            "credentials.json",
            "auth.json",
            ".pem",
            ".pfx",
            "ghp_",
            "github_pat_",
            "api_key=",
            "apikey=",
            "password=",
            "token=",
            ".env",
            ".claude/settings",
            ".codex/auth",
            "private settings",
            "[excluded]",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        || text.chars().any(|c| c != '\r' && plan::unsafe_plan_char(c))
}

// A fresh instance is created only for a new model submission. Redisplay and user edits never restart automation.
#[derive(Default)]
pub(super) struct ReviewLoop {
    started: bool,
    report: String,
    current: Option<Value>,
}
impl ReviewLoop {
    pub(super) fn invalidate(&mut self) {
        if !self.report.is_empty() {
            self.report = "Outdated: the draft changed. Audit again for current findings.".into();
        }
        self.current = None;
    }
    pub(super) fn present(
        &mut self,
        session: &mut Session,
        view: &mut Value,
        ui: &mut dyn Ui,
    ) -> Result<Option<Value>, String> {
        if view["action"] != "review" {
            return ui.plan_review(view.clone()).map(Some);
        }
        if session.history.plan.text.is_empty() {
            let reply = ui.plan_review(view.clone())?;
            session.active()?;
            return Ok((reply != json!({"outcome":"invalidate"})).then_some(reply));
        }
        let settings = session
            .audit_settings()
            .unwrap_or_else(|e| json!({"effective":"manual","error":e}));
        view["auditSettings"] = settings.clone();
        if self
            .current
            .as_ref()
            .is_some_and(|old| session.ensure_current(old).is_err())
        {
            self.invalidate();
        }
        let first = !std::mem::replace(&mut self.started, true);
        if first {
            if let Some(record) = &session.history.plan.review_record {
                self.report = format!(
                    "Historical review only (not revalidated). Request a new audit to refresh.\n{}",
                    record["report"].as_str().unwrap_or("Unavailable")
                );
            }
        }
        view["auditReport"] = json!(self.report);
        let auto = first && session.history.plan.review_record.is_none() && settings["effective"] != "manual";
        let reply = if auto {
            json!({"outcome":settings["effective"]})
        } else {
            ui.plan_review(view.clone())?
        };
        session.active()?;
        let action = reply["outcome"].as_str().unwrap_or_default();
        if reply == json!({"outcome":"invalidate"}) {
            self.invalidate();
            return Ok(None);
        }
        if action == "audit-mode" {
            let scope = reply["scope"]
                .as_str()
                .filter(|s| matches!(*s, "thread" | "project"))
                .ok_or("Unexpected setting scope")?;
            let mode = reply["mode"]
                .as_str()
                .filter(|s| !s.contains(char::is_whitespace))
                .ok_or("Unexpected mode")?;
            self.report = session.audit_command(&format!("audit-mode {scope} {mode}"))?;
            self.current = None;
            return Ok(None);
        }
        if !matches!(action, "audit" | "audit-and-revise") {
            if matches!(action, "approve" | "clear")
                && self
                    .current
                    .as_ref()
                    .is_some_and(|s| session.ensure_current(s).is_err())
            {
                self.invalidate();
                return Ok(None);
            }
            return Ok(Some(reply));
        }
        if reply.as_object().is_none_or(|o| o.len() != 1) {
            return Err("Unexpected audit input".into());
        }
        self.current = None;
        let mut run = Run::new(session);
        session.record_audit(
            &run,
            "Pending independent review. Interrupted attempts are not replayed.",
        )?;
        let result = run.execute(session, ui, action == "audit-and-revise", auto, &settings);
        session.active()?;
        self.report = match result {
            Ok((snapshot, report)) => {
                self.current = Some(snapshot);
                report
            }
            Err(e) if e.starts_with("Cancelled") => format!("Cancelled: {e}. No implementation approved."),
            Err(e) => format!(
                "Incomplete: {e}. No implementation approved. Review manually or explicitly request another audit."
            ),
        };
        self.report.push_str(&run.trail());
        if session.history.plan.text != run.initial {
            self.report.push_str(&format!(
                "\nBefore the {} saved revision(s):\n{}",
                run.revisions, run.initial
            ));
        }
        session.record_audit(&run, &self.report)?;
        Ok(None)
    }
}

impl Session {
    fn audit_snapshot(&self, expected: &Value) -> Result<Value, String> {
        self.active()?;
        if !self.history.plan.active || self.history.plan.text.trim().is_empty() {
            return Err("Review requires a saved active draft".into());
        }
        let settings = self.audit_settings()?;
        if &settings != expected {
            return Err("Review inputs changed; select them again".into());
        }
        let paths = settings["inputs"]
            .as_array()
            .filter(|a| (2..=9).contains(&a.len()))
            .ok_or("Missing criteria or evidence. Set /plan audit-inputs criteria.md | source.rs before submission")?;
        let task = self
            .history
            .plan
            .task
            .as_deref()
            .ok_or("Missing original text-only task; review manually")?;
        if excluded(task) || excluded(&self.history.plan.text) {
            return Err("Required text contains excluded information".into());
        }
        let mut evidence = Vec::new();
        let mut size = task.len() + self.history.plan.text.len();
        for path in paths {
            let path = path.as_str().ok_or("Invalid evidence path")?;
            if excluded(&path.replace('\\', "/"))
                || Path::new(path)
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err("Excluded evidence path".into());
            }
            let (boundary, input) = self.evidence(path);
            if self.policy.decide("Read", &input) == permissions::Decision::Deny {
                return Err("Evidence denied by policy".into());
            }
            let content = files::read_raw_text(&boundary, Path::new(path))?;
            size += content.len();
            if size > 128 * 1024 || content.trim().is_empty() || excluded(&content) {
                return Err("Empty, excluded or oversized required evidence".into());
            }
            evidence.push(json!({"file":path,"content":content}));
        }
        let criteria = evidence.remove(0);
        Ok(
            json!({"task":task,"criteria":criteria,"evidence":evidence,"plan":self.history.plan.text,"generation":self.history.plan.generation,"settings":settings}),
        )
    }
    /// Inputs are kept relative to the workspace, so `/cd` cannot make them name other files.
    /// Policy and hooks get the location that is read.
    fn evidence(&self, path: &str) -> (PathBuf, Value) {
        let boundary = self.boundary(&self.root);
        let input = if boundary == self.root {
            json!({"file_path":path})
        } else {
            json!({"file_path":boundary.join(path)})
        };
        (boundary, input)
    }
    fn record_audit(&mut self, run: &Run, report: &str) -> Result<(), String> {
        let before = self.history.plan.clone();
        self.history.plan.review_record = Some(run.record(&self.history.plan.text, report));
        self.history.plan.changed = true;
        self.persist_plan(before, Value::Null, "agent_plan_review")
    }
}

struct Run {
    id: String,
    initial: String,
    previous: Option<Value>,
    attempt: usize,
    revisions: usize,
    seen: HashSet<String>,
    binding: Value,
    reviewer: Value,
    last: Value,
    changes: Vec<String>,
}
impl Run {
    fn new(session: &Session) -> Self {
        let initial = session.history.plan.text.clone();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            seen: HashSet::from([digest(&initial)]),
            initial,
            attempt: 0,
            previous: None,
            binding: Value::Null,
            reviewer: Value::Null,
            last: Value::Null,
            changes: Vec::new(),
            revisions: 0,
        }
    }
    fn trail(&self) -> String {
        format!(
            "\nLast confirmed findings (historical unless rechecked): {}\nSaved changes: {}",
            self.last,
            json!(self.changes)
        )
    }
    fn record(&self, text: &str, report: &str) -> Value {
        json!({"review":self.id,"attempt":self.attempt,"revision":self.revisions,"planDigest":digest(text),"binding":self.binding,"reviewer":self.reviewer,"report":report})
    }
    fn execute(
        &mut self,
        session: &mut Session,
        ui: &mut dyn Ui,
        revise: bool,
        auto: bool,
        settings: &Value,
    ) -> Result<(Value, String), String> {
        if &session.audit_settings()? != settings {
            return Err("Review settings changed".into());
        }
        let mut findings = Value::Null;
        loop {
            // Every new reviewer round obtains fresh Read decisions. Never report success
            // to a hook until its actual file read succeeds. Compare again after hooks.
            let mut selected = Vec::new();
            for file in settings["inputs"].as_array().into_iter().flatten() {
                let path = file.as_str().ok_or("Invalid evidence path")?;
                if excluded(&path.replace('\\', "/"))
                    || Path::new(path)
                        .components()
                        .any(|c| !matches!(c, std::path::Component::Normal(_)))
                {
                    return Err("Excluded evidence path".into());
                }
                let (boundary, input) = session.evidence(path);
                let mut payload = json!({"tool_name":"Read","tool_input":input,"reviewSelection":true,"tool_use_id":uuid::Uuid::new_v4().to_string()});
                session.authorize("Read", &input, &mut payload, None, ui)?;
                let result = files::read_raw_text(&boundary, Path::new(path)).and_then(|text| {
                    if excluded(&text) || text.trim().is_empty() || text.len() > 128 * 1024 {
                        return Err("Empty, excluded or oversized evidence".into());
                    }
                    selected.push(digest(&text));
                    Ok(json!("Selected review evidence read"))
                });
                session.after_tool("Read", payload, result, None)?;
            }
            let snapshot = session.audit_snapshot(settings)?;
            if !std::iter::once(&snapshot["criteria"])
                .chain(snapshot["evidence"].as_array().unwrap())
                .map(|v| digest(v["content"].as_str().unwrap()))
                .eq(selected)
            {
                return Err("Evidence changed after permission; start another review".into());
            }
            let review = self.send(session, ui, &snapshot, false, &findings, auto)?;
            let status = review["status"].as_str().ok_or("Missing verdict")?;
            let rows = review["findings"].as_array().ok_or("Missing findings")?;
            if !matches!(status, "reviewed" | "changes requested" | "incomplete" | "disputed")
                || (status == "reviewed") != rows.is_empty()
                || rows.iter().any(|r| {
                    ["anchor", "severity", "problem", "fix"]
                        .iter()
                        .any(|k| r[*k].as_str().is_none_or(|s| s.trim().is_empty()))
                })
            {
                return Err("Malformed independent review".into());
            }
            self.reviewer = self.binding.clone();
            self.last = review.clone();
            let repeated = review == findings;
            if status != "changes requested" || !revise || repeated || self.revisions >= 3 {
                let stop = if repeated {
                    "Repeated findings; manual decision required."
                } else if self.revisions >= 3 {
                    "Revision limit reached."
                } else {
                    ""
                };
                return Ok((
                    snapshot,
                    format!("{status} · {} saved revisions. {stop}", self.revisions),
                ));
            }
            findings = review;
            let author = self.send(session, ui, &snapshot, true, &findings, auto)?;
            let explanation = author["changes"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or("Author did not explain the revision or disagreement")?;
            if !author["disputed"].is_boolean() {
                return Err("Missing dispute decision".into());
            }
            if author["disputed"] != false {
                return Ok((snapshot, format!("Disputed; decide manually. {findings}\n{author}")));
            }
            let candidate = author["plan"].as_str().ok_or("No revised plan returned")?;
            if !self.seen.insert(digest(&candidate.replace("\r\n", "\n"))) {
                return Ok((snapshot, format!("Repeated proposal; review manually. {findings}")));
            }
            let mut pending = self.record(candidate,&format!("Saved candidate awaiting recheck. Interrupted attempts are not replayed.{}\nCandidate changes: {explanation}",self.trail()));
            pending["revision"] = json!(self.revisions + 1);
            session.save_review_draft(candidate, ui, Some((&snapshot, pending)))?;
            self.previous = Some(snapshot);
            self.revisions += 1;
            self.changes.push(explanation.to_owned());
        }
    }
    fn send(
        &mut self,
        session: &Session,
        ui: &mut dyn Ui,
        snapshot: &Value,
        author: bool,
        findings: &Value,
        auto: bool,
    ) -> Result<Value, String> {
        self.attempt += 1;
        let role = if author { "author" } else { "reviewer" };
        let model = if author {
            session.provider.model.as_str()
        } else {
            "gpt-6.3-astra"
        };
        if session.provider.name != "chatgpt" {
            return Err("No isolated subscription route with a verified cost ceiling for this provider".into());
        }
        let binding = json!({"project":settings::project(session.history.launch_root()),"session":session.history.id.to_string(),"review":self.id,"attempt":self.attempt,"role":role,"model":model,"digest":digest(&snapshot.to_string())});
        self.binding = binding.clone();
        if !ui.review_broker() && snapshot["settings"]["direct"] != true {
            return Err("No broker. Explicitly configure /plan audit-direct codex-subscription for this thread".into());
        }
        let previous = self.previous.as_ref().filter(|old| {
            !author
                && ["task", "criteria", "evidence"]
                    .iter()
                    .all(|key| old[*key] == snapshot[*key])
        });
        let packet = json!({"binding":binding,"task":snapshot["task"],"criteria":snapshot["criteria"],"evidence":snapshot["evidence"],"plan":snapshot["plan"],"previousFindings":findings,
            "scope": if previous.is_some() {"Recheck changed proposal sections, affected dependencies and unresolved findings"} else {"Full assessment"},
            "priorPlan":previous.map(|old|&old["plan"])});
        let content = serde_json::to_string_pretty(&packet).map_err(|e| e.to_string())?;
        if excluded(&content) || content.len() > 256 * 1024 {
            return Err("Excluded or oversized review packet".into());
        }
        let view = json!({"action":"audit-preview","provider":"chatgpt","author":model,"role":role,"packet":content,"automatic":auto,"attempt":self.attempt});
        let result = Self::dispatch(session, ui, view, model, content, author, snapshot);
        if !ui.review_finished() {
            return Err("Cancelled independent review".into());
        }
        session.ensure_current(snapshot)?;
        result
    }
    fn dispatch(
        session: &Session,
        ui: &mut dyn Ui,
        view: Value,
        model: &str,
        content: String,
        author: bool,
        snapshot: &Value,
    ) -> Result<Value, String> {
        let response = ui.plan_review(view)?;
        if response["outcome"] != "send" {
            return Err("Cancelled before dispatch".into());
        }
        if ui.review_cancelled() {
            return Err("Cancelled before dispatch".into());
        }
        let admit = || -> Result<Option<Box<dyn ReviewSeat>>, String> {
            let seat = if author { None } else { ui.review_seat()? };
            if let Some(guard) = &seat {
                if guard.destination() != ("openai", model) {
                    return Err("Reviewer assignment changed".into());
                }
            } else if !author && snapshot["settings"]["direct"] != true {
                return Err(
                    "No broker. Explicitly configure /plan audit-direct codex-subscription for this thread".into(),
                );
            }
            session.ensure_current(snapshot)?;
            Ok(seat)
        };
        #[cfg(test)]
        {
            let _seat = admit()?;
            ui.review_fixture(&content, author)
        }
        #[cfg(not(test))]
        transport::query(session, model, content, author, ui, admit)
    }
}
impl Session {
    pub(super) fn ensure_current(&self, snapshot: &Value) -> Result<(), String> {
        if self.audit_snapshot(&snapshot["settings"])? != *snapshot {
            return Err("Outdated review: task, evidence or draft changed".into());
        }
        Ok(())
    }
}
