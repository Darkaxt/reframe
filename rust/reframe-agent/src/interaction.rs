//! Interactive main-session tools. OpenClaude 2fb88b8 AskUserQuestion and ExitPlanModeV2.
use super::*;

#[derive(Debug, PartialEq)]
enum Decision {
    Enter,
    Leave,
    Save(String),
    Revise,
    Approve { clear: bool },
}
struct Review {
    decision: Decision,
    feedback: String,
    images: Attachments,
}
impl Review {
    fn parse(reply: &Value, view: &Value) -> Result<Self, String> {
        let fields = reply.as_object().ok_or("Plan review cancelled")?;
        let action = view["action"].as_str().ok_or("Invalid plan view")?;
        let outcome = reply["outcome"].as_str().ok_or("Missing review decision")?;
        let decision = match (action, outcome) {
            ("enter", "enter") => Decision::Enter,
            ("edit" | "review", "save") => Decision::Save(reply["plan"].as_str().ok_or("Missing draft")?.into()),
            ("review", "leave") => Decision::Leave,
            ("review", "revise") => Decision::Revise,
            ("review", "approve" | "clear")
                if view["plan"].as_str().is_some_and(|p| !p.trim().is_empty())
                    && (outcome != "clear" || view["canClear"] == true) =>
            {
                Decision::Approve {
                    clear: outcome == "clear",
                }
            }
            _ => return Err("Decision unavailable for this plan".into()),
        };
        for key in fields.keys() {
            match key.as_str() {
                "outcome" => (),
                "plan" if matches!(decision, Decision::Save(_)) => (),
                "feedback" if matches!(decision, Decision::Approve { .. } | Decision::Revise) => (),
                "images" if decision == Decision::Revise => (),
                _ => return Err("Unexpected plan decision field".into()),
            }
        }
        let feedback = fields
            .get("feedback")
            .map_or(Some(""), Value::as_str)
            .ok_or("Invalid feedback")?;
        if feedback.len() > 8192 {
            return Err("Feedback exceeds 8 KiB".into());
        }
        let images = decode_images(reply, view["provider"].as_str().ok_or("Missing provider")?)?;
        if decision == Decision::Revise && feedback.trim().is_empty() && images.blocks.is_empty() {
            return Err("Supply feedback or cancel to keep planning".into());
        }
        Ok(Self {
            decision,
            feedback: feedback.into(),
            images,
        })
    }
}
fn decode_images(reply: &Value, provider: &str) -> Result<Attachments, String> {
    let Some(images) = reply.get("images") else {
        return Ok(Attachments::default());
    };
    let images = Attachments::from_encoded(images.as_array().ok_or("Invalid attachments")?)?;
    images.validate(provider)?;
    Ok(images)
}
fn with_images(text: String, images: Attachments) -> Value {
    if images.blocks.is_empty() {
        return Value::String(text);
    }
    let mut blocks = vec![json!({"type":"text","text":text})];
    blocks.extend(images.blocks);
    Value::Array(blocks)
}
impl Attachments {
    pub fn encoded(&self) -> Vec<String> {
        self.blocks
            .iter()
            .filter_map(|b| b["source"]["data"].as_str().map(str::to_owned))
            .collect()
    }
}
impl Session {
    pub(super) fn interaction(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        ui: &mut dyn Ui,
    ) -> Result<Value, String> {
        self.interview_boundary = true;
        if name == "AskUserQuestion" {
            let qs = question::validate(input)?;
            let mut payload = json!({"tool_name":name,"tool_input":input,"tool_use_id":id});
            self.authorize(name, input, &mut payload, None, ui)?;
            let view = json!({"questions":qs,"planning":self.history.plan.active,"provider":self.provider.name,
                "path":"session://plan.md","plan":self.history.plan.text,"highlight":true,
                "reason":"Only you can answer. A response never grants tool permission.",
                "format":if question::format()==question::PreviewFormat::Html {"html"} else {"markdown"}});
            let mut more = false;
            let result = ui.interview(view).and_then(|reply| {
                self.active()?;
                let mut answer = question::answer(qs,reply,self.history.plan.active)?;
                let images = decode_images(&answer,&self.provider.name)?;
                answer.as_object_mut().unwrap().remove("images");
                payload["interaction"] = json!({"answers":answer["answers"],"annotations":answer["annotations"],"outcome":answer["outcome"]});
                more = answer["outcome"] == "more";
                Ok(with_images(answer["text"].as_str().ok_or("Missing answer")?.into(),images))
            });
            let result = self.after_tool(name, payload, result, None)?;
            self.history.plan.questions_requested(more);
            return Ok(result);
        }
        let mut edited = false;
        let mut audit = plan_audit::ReviewLoop::default();
        loop {
            let args = self.history.plan.transition_input(name, input)?;
            let mut payload = json!({"tool_name":name,"tool_input":args,"tool_use_id":id});
            self.authorize(name, &args, &mut payload, None, ui)?;
            let enter = name == "EnterPlanMode";
            let mut view = self.plan_view(if enter { "enter" } else { "review" });
            view["reason"] = payload["reviewReason"].clone();
            view["edited"] = json!(edited);
            if args["allowedPrompts"].is_array() {
                view["allowedPrompts"] = args["allowedPrompts"].clone();
            }
            let Some(reply) = audit.present(self, &mut view, ui)? else {
                continue;
            };
            self.active()?;
            let parsed = if enter && reply["outcome"] == "decline" {
                Err("Declined entry to plan mode. This is not permission to execute.".to_owned())
            } else {
                Review::parse(&reply, &view)
            };
            let review = match parsed {
                Ok(r) => r,
                Err(e) => {
                    payload["reason"] = json!(e);
                    self.hook("PermissionDenied", payload.clone())?;
                    return self.after_tool(name, payload, Err(e), None);
                }
            };
            let mut message = match review.decision {
                Decision::Save(text) => {
                    self.save_review_draft(&text, ui, None)?;
                    audit.invalidate();
                    edited = true;
                    continue;
                }
                Decision::Leave if self.history.plan.text.is_empty() => {
                    "Exited empty plan without approval. Do not start implementation.".to_owned()
                }
                Decision::Leave => "Left plan mode without approval. Do not start implementation.".to_owned(),
                Decision::Revise => "Plan not approved. Keep planning and revise according to the feedback.".to_owned(),
                _ => self.history.plan.notice(enter),
            };
            if edited {
                message.push_str("\nPlan was edited by the user.");
            }
            if !review.feedback.is_empty() {
                message.push_str("\nUser feedback: ");
                message.push_str(&review.feedback);
            }
            payload["interaction"] = json!({"outcome":reply["outcome"],"mode":"manual","filePath":"session://plan.md","isAgent":false,"hasTaskTool":false,"planWasEdited":edited,"plan":if self.history.plan.text.is_empty(){Value::Null}else{json!(self.history.plan.text)},"feedback":review.feedback});
            let result = self.after_tool(name, payload, Ok(with_images(message.clone(), review.images)), None)?;
            self.active()?;
            if review.decision != Decision::Revise {
                self.history.plan.transition(enter);
                if matches!(review.decision, Decision::Approve { .. }) {
                    self.history.plan.approved();
                }
            }
            self.leave_turn = review.decision == Decision::Leave;
            if matches!(review.decision, Decision::Approve { clear: true }) {
                self.clear_seed = Some(message);
            }
            return Ok(result);
        }
    }
    pub(super) fn plan_command(&mut self, args: &str, ui: &mut dyn Ui) -> Result<Option<String>, String> {
        if !ui.interviews_allowed() {
            return Err("Planning requires an interactive main session".into());
        }
        self.active()?;
        let before = self.history.plan.clone();
        if args.starts_with("audit-") {
            ui.local(&self.audit_command(args)?)?;
        } else if args == "export" {
            self.plan_export(ui)?;
        } else if args == "leave" || !before.active {
            let enter = args != "leave";
            if enter == before.active {
                return Err("Not in plan mode".into());
            }
            let index = usize::from(!enter);
            let name = if enter { "EnterPlanMode" } else { "ExitPlanMode" };
            if !self.visible(&plan::schemas()[index]) {
                return Err("Plan transition denied by policy".into());
            }
            let input = if enter {
                json!({})
            } else {
                json!({"leaveWithoutApproval":true})
            };
            let mut payload =
                json!({"tool_name":name,"tool_input":input,"tool_use_id":uuid::Uuid::new_v4().to_string()});
            self.authorize(name, &input, &mut payload, None, ui)?;
            if payload["requireConfirmation"] == true {
                let action = if enter { "enter" } else { "leave" };
                let mut view = self.plan_view(action);
                view["reason"] = payload["reviewReason"].clone();
                if ui.plan_review(view)? != json!({"outcome":action}) {
                    payload["reason"] = json!("Plan command declined");
                    self.hook("PermissionDenied", payload)?;
                    return Err("Plan command declined".into());
                }
                self.active()?;
            }
            let message = if enter {
                "Enabled plan mode"
            } else {
                "Left plan mode without approving implementation"
            };
            self.after_tool(name, payload, Ok(json!(message)), None)?;
            self.active()?;
            self.history.plan.transition(enter);
            self.persist_plan(before, Value::Null, "agent_plan")?;
            if enter && !args.is_empty() && args != "open" {
                return Ok(Some(args.to_owned()));
            }
            ui.local(message)?;
        } else if args.split_whitespace().next() == Some("open") {
            let view = self.plan_view("edit");
            let reply = ui.plan_review(view.clone())?;
            self.active()?;
            if reply.is_null() {
                ui.local("Plan editing cancelled")?;
            } else if let Decision::Save(text) = Review::parse(&reply, &view)?.decision {
                self.save_review_draft(&text, ui, None)?;
                ui.local("Saved session://plan.md; no implementation approved")?;
            }
        } else if before.text.is_empty() {
            ui.local("Already in plan mode. No plan written yet.")?;
        } else {
            ui.local(&format!("Current Plan: session://plan.md\n{}\nUse /plan open to edit, /plan export to save a copy or /plan leave to exit without approval.",before.text))?;
        }
        Ok(None)
    }
    fn plan_export(&mut self, ui: &mut dyn Ui) -> Result<(), String> {
        if self.history.plan.text.is_empty() {
            return Err("No plan written yet".into());
        }
        let dir = self
            .plugins
            .settings_origin
            .as_ref()
            .and_then(|(_, _, s)| s["plansDirectory"].as_str())
            .map(Path::new)
            .filter(|p| {
                !p.as_os_str().is_empty() && p.components().all(|c| matches!(c, std::path::Component::Normal(_)))
            })
            .unwrap_or(Path::new("plans"));
        let id = self.history.id;
        let path = dir.join(format!("{id}-{}.md", uuid::Uuid::new_v4()));
        let input = json!({"file_path":path,"content":self.history.plan.text});
        let mut payload =
            json!({"tool_name":"Write","tool_input":input,"tool_use_id":uuid::Uuid::new_v4().to_string()});
        self.authorize_route("Write", &input, &mut payload, None, ui, true)?;
        let result = files::export_plan(&self.root, &path, &self.history.plan.text, &self.cancel).map(Value::String);
        self.after_tool("Write", payload, result, None)?;
        ui.local(&format!("Plan exported to {}", path.display()))
    }
    fn plan_view(&self, action: &str) -> Value {
        let percent = self
            .history
            .input_tokens
            .zip(models::context(&self.provider.model))
            .map(|(n, max)| n.saturating_mul(100).checked_div(u64::from(max)).unwrap_or(0).min(100));
        json!({"action":action,"plan":self.history.plan.text,"path":"session://plan.md","provider":self.provider.name,
            "author":self.provider.model,"allowedPrompts":[],"canClear":self.can_clear_plan,"usedPercent":percent,"edited":false})
    }
    pub(super) fn save_review_draft(
        &mut self,
        text: &str,
        ui: &mut dyn Ui,
        snapshot: Option<&Value>,
    ) -> Result<(), String> {
        let mut draft = self.history.plan.clone();
        let message = draft.save(text)?;
        let args = json!({"file_path":"session://plan.md","content":draft.text});
        let mut payload = json!({"tool_name":"Write","tool_input":args,"tool_use_id":uuid::Uuid::new_v4().to_string()});
        payload["reviewSelection"] = json!(true);
        self.authorize("Write", &args, &mut payload, None, ui)?;
        self.after_tool("Write", payload, Ok(Value::String(message)), None)?;
        if let Some(snapshot) = snapshot {
            self.ensure_current(snapshot)?;
            // Durable interruption marker prevents restore from auto-submitting a saved candidate.
            draft.review_record = self.history.plan.review_record.clone();
        }
        self.active()?;
        let before = std::mem::replace(&mut self.history.plan, draft);
        self.persist_plan(before, Value::Null, "agent_plan")
    }
    pub(super) fn persist_plan(&mut self, before: plan::Plan, message: Value, kind: &str) -> Result<(), String> {
        if let Err(e) = self.history.append(&self.provider.name, message, kind) {
            self.history.plan = before;
            self.clear_seed = None;
            self.leave_turn = false;
            return Err(format!(
                "Could not persist review or tool results; no further actions started: {e}"
            ));
        }
        // A later tool-result failure must not undo an independently synced draft or review.
        if self.needs_recovery && matches!(kind, "agent_plan" | "agent_plan_review") {
            self.review_checkpoint = Some(self.history.plan.clone());
        }
        Ok(())
    }
}
