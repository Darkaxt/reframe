//! Plan entry, review and in-console draft editing. An edited draft is only ever returned as a save.
use super::*;
use serde_json::json;

const MAX_PLAN: usize = 32 * 1024;
const MAX_FEEDBACK: usize = 8192;

const EDIT_HELP: &str = "  edit           rewrite the whole draft; edit N or edit N-M replaces those lines
  insert N       add lines before line N; append adds them at the end; delete N-M removes lines
  show           print the draft; discard drops unsaved edits
  save           save the edited draft; this approves nothing";
const REVIEW_HELP: &str = "  approve        accept exactly the saved plan shown and keep this conversation
  approve-clear  the same with a cleared context, when offered
  revise         keep planning; needs feedback or an image
  feedback       write feedback for approve or revise; feedback clear removes it
  attach FILE    attach a workspace image for revise; images lists, remove N removes
  leave          end planning without approving or starting anything";

struct Review<'s, 't, 'v> {
    screen: &'s mut Screen<'t>,
    view: &'v Value,
    saved: &'v str,
    draft: String,
    /// The draft was changed at least once in this view, even if the change was undone.
    touched: bool,
    /// False when only the draft is being edited (/plan open).
    deciding: bool,
    feedback: String,
    images: Vec<Image>,
}

pub(super) fn run(screen: &mut Screen, view: &Value) -> Step<Value> {
    let deciding = match view["action"].as_str() {
        Some("audit-preview") => {
            let packet = view["packet"].as_str().ok_or("Missing review packet")?;
            screen.say(&format!(
                "{} · direct Codex / {} · request {}",
                view["role"], view["author"], view["attempt"]
            ))?;
            screen.body("Exact outbound review packet", packet, None, false)?;
            if view["automatic"] != true
                && screen.prompt("Type send to share this packet, anything else cancels")? != "send"
            {
                return Ok(Value::Null);
            }
            // An Esc typed before this notice must not cancel the review it announces.
            screen.terminal.discard_pending()?;
            screen.say(
                "Checking quota and reviewing. No tool permissions granted.
Press Esc to cancel only this review and decide manually; the saved draft is kept. Ctrl+C stops the console.",
            )?;
            return Ok(json!({"outcome":"send"}));
        }
        Some("leave") => {
            screen.reason(view)?;
            return if screen.prompt("Type leave to exit without approval, anything else cancels")? == "leave" {
                Ok(json!({"outcome":"leave"}))
            } else {
                Ok(Value::Null)
            };
        }
        Some("enter") => return enter(screen, view),
        Some("review") => true,
        Some("edit") => false,
        _ => return Err("Invalid plan view".into()),
    };
    let saved = view["plan"].as_str().ok_or("Missing plan")?;
    // After a failed save the engine hands the unsaved draft back.
    let draft = view["draft"].as_str().unwrap_or(saved).to_owned();
    let mut review = Review {
        screen,
        view,
        saved,
        touched: draft != saved,
        draft,
        deciding,
        feedback: String::new(),
        images: Vec::new(),
    };
    review.render()?;
    if let Some(error) = view["saveError"].as_str() {
        let kept = if review.edited() {
            " Your unsaved draft is shown above: save tries again, edit changes it, discard drops it."
        } else {
            ""
        };
        review
            .screen
            .say(&format!("Not saved: {}.{kept}", inline(error.trim_end_matches('.'))))?;
    }
    let label = if deciding { "plan review" } else { "plan editor" };
    loop {
        let line = review.screen.prompt(label)?;
        match review.act(&line)? {
            Next::Done(reply) => return Ok(reply),
            Next::Redraw => review.render()?,
            Next::Stay => {}
        }
    }
}

fn enter(screen: &mut Screen, view: &Value) -> Step<Value> {
    screen.say(
        "\nEnter plan mode?
The model explores the code read-only, looks for existing patterns, designs a strategy and presents it for your review.
Nothing is changed until you approve a plan. Tool permissions stay as they are.",
    )?;
    screen.reason(view)?;
    screen.say("  enter    start planning\n  decline  do not plan; this does not permit any action by itself\n  cancel   dismiss")?;
    loop {
        match screen.prompt("plan mode")?.to_ascii_lowercase().as_str() {
            "enter" => return Ok(json!({"outcome": "enter"})),
            "decline" => {
                screen.say("Declined. Plan mode was not entered and no action was approved.")?;
                return Ok(json!({"outcome":"decline"}));
            }
            "cancel" => return Err(End::Cancel),
            _ => screen.say("Type enter, decline or cancel.")?,
        }
    }
}

/// A 1-based line or inclusive range, returned zero-based and half-open.
fn lines_range(text: &str, count: usize) -> Option<Range<usize>> {
    let text = narrow(text);
    let (first, last) = text.split_once('-').unwrap_or((text.as_str(), text.as_str()));
    let range = one_number(first, count)?..one_number(last, count)? + 1;
    (range.start < range.end).then_some(range)
}

fn splice(draft: &str, range: Range<usize>, text: Option<&str>) -> String {
    let rows: Vec<&str> = draft.split_inclusive('\n').collect();
    let mut out = rows[..range.start].concat();
    if let Some(text) = text {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(text);
        // Replacing an unterminated last line keeps it unterminated.
        if range.is_empty() || rows[range.end - 1].ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&rows[range.end..].concat());
    out
}

fn plan_problem(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return Some("the plan is empty".into());
    }
    if text.len() > MAX_PLAN {
        return Some(format!(
            "it has {} bytes and the limit is {MAX_PLAN} (32 KiB)",
            text.len()
        ));
    }
    source_lines(text)
        .iter()
        .position(|l| l.contains(reframe_agent::unsafe_plan_char))
        .map(|i| {
            format!(
                "line {} contains control or text-direction characters (shown as \\u{{..}}); write that line again without them",
                i + 1
            )
        })
}

fn feedback_problem(text: &str) -> Option<&'static str> {
    if text.len() > MAX_FEEDBACK {
        Some("the feedback exceeds 8 KiB; shorten it")
    } else if text.contains(is_unsafe) {
        Some("the feedback contains control or text-direction characters; write it again")
    } else {
        None
    }
}

impl Review<'_, '_, '_> {
    fn edited(&self) -> bool {
        self.draft != self.saved
    }

    fn render(&mut self) -> Step<()> {
        let view = self.view;
        self.screen.say(if self.deciding {
            "\nPlan review"
        } else {
            "\nPlan editor"
        })?;
        if let Some(author) = view["author"].as_str() {
            self.screen.say(&format!("Author: {}", inline(author)))?;
        }
        if view["edited"] == true {
            self.screen.say("This plan includes your saved edits.")?;
        }
        let path = inline(view["path"].as_str().unwrap_or("session plan"));
        let state = if self.edited() { " (UNSAVED EDITS)" } else { "" };
        self.screen.body(&format!("{path}{state}"), &self.draft, None, false)?;
        if self.deciding {
            self.advisory()?;
            if let Some(mode) = view["auditSettings"]["effective"].as_str() {
                self.screen.say(&format!("Independent review ({mode}): audit or audit-and-revise (up to three saved drafts; never approves). Settings: /plan audit-mode"))?;
                if let Some(report) = view["auditReport"].as_str().filter(|s| !s.is_empty()) {
                    let title = if self.touched {
                        "Outdated advisory findings (you changed the draft; audit again for current ones)"
                    } else {
                        "Advisory findings"
                    };
                    self.screen.body(title, report, None, false)?;
                }
            }
            if !self.feedback.is_empty() {
                self.screen.say(&format!("Your feedback: {}", inline(&self.feedback)))?;
            }
            if !self.images.is_empty() {
                self.screen.list_images(&self.images)?;
            }
            self.screen.reason(view)?;
        }
        self.menu()
    }

    fn advisory(&mut self) -> Step<()> {
        let requests: &[Value] = self.view["allowedPrompts"].as_array().map_or(&[], Vec::as_slice);
        if !requests.is_empty() {
            self.screen
                .say("The plan expects to need these actions (information only, not granted):")?;
        }
        for request in requests {
            let tool = inline(request["tool"].as_str().unwrap_or("?"));
            let prompt = inline(request["prompt"].as_str().unwrap_or("?"));
            self.screen.say(&format!("  - {tool}: {prompt}"))?;
        }
        self.screen.say(
            "Approving changes no tool privileges: every action still follows your existing permission settings. Other permission modes cannot be selected here.",
        )
    }

    fn menu(&mut self) -> Step<()> {
        if !self.deciding {
            return self
                .screen
                .say("edit [N-M], insert N, append, delete N-M, show, discard, save, cancel, help");
        }
        if self.edited() {
            return self
                .screen
                .say("Unsaved edits: save them for a fresh review, or discard them. More editing: edit, insert, append, delete, help.");
        }
        let mut out = String::new();
        if self.can_approve() {
            out.push_str("  approve        accept this plan and keep the conversation\n");
            if self.view["canClear"] == true {
                let used = match self.view["usedPercent"].as_u64() {
                    Some(p) => format!("{p}% of the context is used"),
                    None => "context usage unknown".into(),
                };
                out.push_str(&format!(
                    "  approve-clear  accept it and start with a cleared context ({used}; the transcript is kept)\n"
                ));
            }
        } else {
            out.push_str("  The plan is empty, so there is nothing to approve.\n");
        }
        out.push_str(
            "  revise         keep planning with your feedback or image\n  leave          end planning without approval\n  cancel         decide nothing; planning stays active\n  Also: feedback, attach FILE, edit, show, help",
        );
        self.screen.say(&out)
    }

    fn can_approve(&self) -> bool {
        !self.saved.trim().is_empty()
    }

    fn act(&mut self, line: &str) -> Step<Next> {
        let (name, rest) = command(line);
        match name.as_str() {
            "" => self
                .screen
                .say("Nothing entered, nothing decided. Type help for commands.")?,
            "help" | "?" => {
                if self.deciding {
                    self.screen.say(REVIEW_HELP)?;
                }
                self.screen.say(EDIT_HELP)?;
                self.screen.say(
                    "  cancel         close without a decision (Ctrl+Z then Enter too, which also drops unsaved edits)",
                )?;
            }
            "show" => return Ok(Next::Redraw),
            "edit" | "e" | "\u{7}" | "insert" | "append" | "delete" => return self.change(&name, rest),
            "discard" => {
                self.draft = self.saved.to_owned();
                return self.reverted();
            }
            "audit" | "audit-and-revise"
                if self.deciding && rest.is_empty() && self.view["auditSettings"].is_object() =>
            {
                if self.edited() || !self.feedback.is_empty() || !self.images.is_empty() {
                    self.screen
                        .say("Save edits and clear feedback and attachments before starting an audit.")?;
                } else {
                    return Ok(Next::Done(json!({"outcome":name})));
                }
            }
            "save" if rest.is_empty() => return self.save(),
            "cancel" if rest.is_empty() => {
                if self.edited() {
                    self.screen
                        .say("You have unsaved edits. Use save, or discard and then cancel.")?;
                } else {
                    return Err(End::Cancel);
                }
            }
            "feedback" | "attach" | "images" | "remove" if self.deciding => return self.respond(&name, rest),
            "approve" | "approve-clear" | "revise" | "leave" if self.deciding && rest.is_empty() => {
                return self.decide(&name);
            }
            _ => self
                .screen
                .say("Not a command here; nothing changed or decided. Type help.")?,
        }
        Ok(Next::Stay)
    }

    /// The draft equals the saved text again. An edit outdates earlier findings even when undone, so the engine
    /// is told and opens a fresh decision. That reply cannot carry feedback or images, so with those it waits.
    fn reverted(&mut self) -> Step<Next> {
        if !self.deciding || !self.touched || !self.feedback.is_empty() || !self.images.is_empty() {
            return Ok(Next::Redraw);
        }
        self.screen.say(
            "The draft is the saved text again. Findings from before the edit are outdated; nothing was decided.",
        )?;
        Ok(Next::Done(json!({"outcome": "invalidate"})))
    }

    fn change(&mut self, name: &str, rest: &str) -> Step<Next> {
        let count = source_lines(&self.draft).len();
        let range = match name {
            "append" if rest.is_empty() => Some(count..count),
            "append" => None,
            "insert" => one_number(rest, count).map(|i| i..i),
            "delete" => lines_range(rest, count),
            _ if rest.is_empty() => Some(0..count),
            _ => lines_range(rest, count),
        };
        let Some(range) = range else {
            self.screen.say(&format!(
                "Give line numbers from 1 to {count}, for example {name} 2. Nothing changed."
            ))?;
            return Ok(Next::Stay);
        };
        let text = if name == "delete" {
            None
        } else {
            match self.screen.compose("Plan text")? {
                Some(text) => Some(text),
                None => {
                    self.screen.say("Unchanged.")?;
                    return Ok(Next::Stay);
                }
            }
        };
        let next = splice(&self.draft, range, text.as_deref());
        if next.len() > MAX_ENTRY {
            self.screen.say("The draft would exceed 1 MiB. Unchanged.")?;
            return Ok(Next::Stay);
        }
        self.touched |= next != self.draft;
        self.draft = next;
        if self.touched && !self.edited() {
            return self.reverted();
        }
        self.render()?;
        if let Some(problem) = plan_problem(&self.draft).filter(|_| self.edited()) {
            self.screen
                .say(&format!("This draft cannot be saved yet: {problem}. It is kept here."))?;
        }
        Ok(Next::Stay)
    }

    fn save(&mut self) -> Step<Next> {
        let problem = if !self.edited() {
            Some("there are no unsaved edits".to_owned())
        } else if !self.feedback.is_empty() || !self.images.is_empty() {
            // The save reply cannot carry these and the fresh review starts without them.
            Some("saving would drop your feedback or images; use feedback clear and remove N first, and add them again in the fresh review".into())
        } else {
            plan_problem(&self.draft)
        };
        match problem {
            Some(problem) => {
                self.screen.say(&format!("Not saved: {problem}."))?;
                Ok(Next::Stay)
            }
            None => Ok(Next::Done(json!({"outcome": "save", "plan": self.draft}))),
        }
    }

    fn respond(&mut self, name: &str, rest: &str) -> Step<Next> {
        match (name, rest) {
            ("feedback", "") => match self.screen.compose("Feedback")?.filter(|t| !t.trim().is_empty()) {
                Some(text) => {
                    self.screen
                        .say("Feedback kept; it is sent only with approve or revise.")?;
                    if let Some(problem) = feedback_problem(&text) {
                        self.screen.say(&format!("It cannot be sent yet: {problem}."))?;
                    }
                    self.feedback = text;
                }
                None => self.screen.say("Unchanged.")?,
            },
            ("feedback", "clear") => {
                self.feedback.clear();
                self.screen.say("Feedback removed.")?;
            }
            ("feedback", _) => self
                .screen
                .say("Type feedback alone, then write the text; feedback clear removes it.")?,
            ("attach", path) => {
                let attached: Vec<&Image> = self.images.iter().collect();
                match self.screen.attach(&attached, path) {
                    Ok(image) => {
                        self.images.push(image);
                        self.screen.list_images(&self.images)?;
                    }
                    Err(e) => self.screen.say(&format!("Not attached: {}", inline(&e)))?,
                }
            }
            ("images", _) => self.screen.list_images(&self.images)?,
            _ => self.screen.remove_image(&mut self.images, rest)?,
        }
        // Removing the last feedback or image releases an invalidation that waited for it.
        if self.touched && !self.edited() && self.feedback.is_empty() && self.images.is_empty() {
            return self.reverted();
        }
        Ok(Next::Stay)
    }

    fn decide(&mut self, name: &str) -> Step<Next> {
        let approving = name.starts_with("approve");
        let problem = if self.edited() {
            Some("you have unsaved edits. Use save for a fresh review, or discard them")
        } else if approving && !self.can_approve() {
            Some("the plan is empty")
        } else if name == "approve-clear" && self.view["canClear"] != true {
            Some("clearing the context is not available")
        } else if approving && !self.images.is_empty() {
            Some("images can only be sent with revise. Remove them first")
        } else if name == "revise" && self.feedback.is_empty() && self.images.is_empty() {
            Some("write feedback or attach an image first, or use cancel to keep planning without a comment")
        } else if name == "leave" && !(self.feedback.is_empty() && self.images.is_empty()) {
            Some("leave sends no feedback or images. Remove them first, or use revise")
        } else if name == "leave" {
            None
        } else {
            feedback_problem(&self.feedback)
        };
        if let Some(problem) = problem {
            self.screen.say(&format!("Nothing decided: {problem}."))?;
            return Ok(Next::Stay);
        }
        if let Some(problem) = plan_problem(self.saved).filter(|_| approving) {
            self.screen.say(&format!("Nothing decided: {problem}."))?;
            return Ok(Next::Stay);
        }
        let mut reply = json!({"outcome": if name == "approve-clear" { "clear" } else { name }});
        if !self.feedback.is_empty() {
            reply["feedback"] = self.feedback.as_str().into();
        }
        if !self.images.is_empty() {
            reply["images"] = encoded(&self.images);
        }
        Ok(Next::Done(reply))
    }
}
