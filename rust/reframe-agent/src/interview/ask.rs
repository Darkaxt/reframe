//! Question batch: one retained draft per question, a review screen and explicit outcomes.
use super::*;
use serde_json::json;

const PAGE: usize = 20;
/// Engine limit for the text returned to the model. Checked here so that a refusal does not lose the answers.
const MAX_RESULT: usize = 100_000;

const HELP: &str = "Commands (nothing is sent until submit, chat, more or finish):
  1, 2 ...       choose; toggles in multiple choice (1,3 works); only focuses when choices have previews
  j / k          focus the next / previous choice; focus N goes to one
  choose [N]     choose or toggle the focused choice (also: toggle)
  other          write your own answer; other on / other off uses or sets aside the text you wrote
  edit           write the answer to a text or number question, or Other
  notes          add notes to a choice (n); notes alone are not an answer
  preview [N]    show a choice's preview; pgdn, pgup and full read all of it; highlight toggles code marks
  attach FILE    attach an image from the workspace to this question; images lists, remove N removes
  clear [notes|other|images]   remove those, or everything entered for this question
  skip           leave this question unanswered and go on
  next / back    move between questions (> and <); go N opens one; review shows all answers; show redraws
  submit         open the review, then send (one answered single-choice question is sent directly)
  chat           send what you have and talk about the questions first
  more           send what you have and ask for more questions before any work
  finish         only while planning: skip the interview and let the plan be finished
  plan           only while planning: read the current draft
  cancel         decline; no answers are sent. Ctrl+Z then Enter does the same";

#[derive(Default)]
struct Row {
    selected: Vec<usize>,
    other: String,
    other_on: bool,
    notes: String,
    value: String,
    images: Vec<Image>,
    focus: usize,
    top: usize,
}

struct Ask<'s, 't, 'v> {
    screen: &'s mut Screen<'t>,
    view: &'v Value,
    questions: &'v [Value],
    rows: Vec<Row>,
    /// Current question; equal to the question count on the review screen.
    at: usize,
    highlight: bool,
}

pub(super) fn run(screen: &mut Screen, view: &Value) -> Step<Value> {
    let questions = view["questions"]
        .as_array()
        .filter(|q| !q.is_empty())
        .ok_or("Missing questions")?;
    if questions
        .iter()
        .any(|q| kind(q) == "choice" && options(q).is_empty() || !matches!(kind(q), "choice" | "text" | "number"))
    {
        return Err("Invalid question".into());
    }
    let mut ask = Ask {
        screen,
        view,
        questions,
        rows: questions.iter().map(|_| Row::default()).collect(),
        at: 0,
        highlight: view["highlight"] == true,
    };
    ask.screen
        .say("\nThe model asks for your input. Type help for all commands.")?;
    ask.screen.reason(view)?;
    let mut redraw = true;
    loop {
        if redraw {
            ask.render()?;
        }
        let label = if ask.at == questions.len() {
            "review".to_owned()
        } else {
            format!("question {}/{}", ask.at + 1, questions.len())
        };
        let line = ask.screen.prompt(&label)?;
        redraw = match ask.act(&line)? {
            Next::Done(reply) => return Ok(reply),
            Next::Redraw => true,
            Next::Stay => false,
        };
    }
}

fn kind(q: &Value) -> &str {
    q["kind"].as_str().unwrap_or("choice")
}
fn options(q: &Value) -> &[Value] {
    q["options"].as_array().map_or(&[], Vec::as_slice)
}
fn multiple(q: &Value) -> bool {
    q["multiSelect"] == true
}
/// Any preview on a single-choice question switches to the preview view, which has no Other.
fn previews(q: &Value) -> bool {
    kind(q) == "choice" && !multiple(q) && options(q).iter().any(|o| o["preview"].is_string())
}
fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn check_number(q: &Value, raw: &str) -> Result<(), String> {
    let number: f64 = raw
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite())
        .ok_or("Enter a number with . as the decimal mark, without separators or unit")?;
    let min = q["min"].as_f64().ok_or("Invalid number question")?;
    let max = q["max"].as_f64().ok_or("Invalid number question")?;
    if number < min || number > max {
        return Err(format!("Enter a number from {} to {}", q["min"], q["max"]));
    }
    if let Some(step) = q["step"].as_f64() {
        let ratio = (number - min) / step;
        if !ratio.is_finite() || (ratio - ratio.round()).abs() > 1e-9 {
            return Err(format!("Enter a number in steps of {} from {}", q["step"], q["min"]));
        }
    }
    Ok(())
}

impl Row {
    fn other(&self) -> Option<&str> {
        Some(self.other.trim()).filter(|o| self.other_on && !o.is_empty())
    }

    fn answered(&self, q: &Value) -> bool {
        if kind(q) != "choice" {
            return !self.value.trim().is_empty();
        }
        !self.selected.is_empty() || self.other().is_some() || !previews(q) && !self.images.is_empty()
    }

    fn summary(&self, q: &Value) -> String {
        if !self.answered(q) {
            return "(unanswered)".into();
        }
        if kind(q) != "choice" {
            let unit = q["unit"].as_str().map(|u| format!(" {u}")).unwrap_or_default();
            return format!("{}{unit}", self.value.trim());
        }
        let mut parts: Vec<&str> = self
            .selected
            .iter()
            .map(|i| text_of(&options(q)[*i]["label"]))
            .collect();
        parts.extend(self.other());
        if parts.is_empty() {
            parts.push("[Other: attached image]");
        }
        parts.join(", ")
    }

    /// The reply row and an upper estimate of the text it adds to the result.
    fn reply(&self, q: &Value) -> Result<(Value, usize), String> {
        let mut size = q["question"].to_string().len() + 64;
        if !self.answered(q) {
            if !self.images.is_empty() || !self.notes.is_empty() {
                return Err("has notes or images but no answer. Answer it, or use clear to remove them".into());
            }
            return Ok((Value::Null, size));
        }
        if [&self.value, &self.notes]
            .into_iter()
            .map(String::as_str)
            .chain(self.other())
            .any(|t| t.contains(is_unsafe))
        {
            return Err(
                "contains control or text-direction characters (shown as \\u{..}). Write that text again".into(),
            );
        }
        size += json!(self.summary(q)).to_string().len() + self.notes.len() + 24 * self.images.len();
        let mut row = if kind(q) == "choice" {
            if let [only] = self.selected[..] {
                size += options(q)[only]["preview"].as_str().map_or(0, str::len);
            }
            json!({"selected": self.selected})
        } else {
            if kind(q) == "number" {
                check_number(q, self.value.trim())?;
            }
            json!({"value": self.value.trim()})
        };
        if let Some(other) = self.other() {
            row["other"] = other.into();
        }
        if !self.notes.is_empty() {
            row["notes"] = self.notes.as_str().into();
        }
        if !self.images.is_empty() {
            row["images"] = encoded(&self.images);
        }
        Ok((row, size))
    }
}

impl<'v> Ask<'_, '_, 'v> {
    /// The current question, or None after explaining that the review screen has none.
    fn current(&mut self) -> Step<Option<&'v Value>> {
        let questions = self.questions;
        if self.at == questions.len() {
            self.screen.say("Open a question first: go N, or back.")?;
        }
        Ok(questions.get(self.at))
    }

    fn render(&mut self) -> Step<()> {
        let mut chips = String::from("\n");
        for (i, (q, row)) in self.questions.iter().zip(&self.rows).enumerate() {
            let here = if i == self.at { ">" } else { " " };
            let state = if row.answered(q) { "answered" } else { "open" };
            chips.push_str(&format!(
                "{here}[{} {}: {state}] ",
                i + 1,
                inline(text_of(&q["header"]))
            ));
        }
        self.screen.say(chips.trim_end())?;
        let Some(q) = self.questions.get(self.at) else {
            return self.render_review();
        };
        let row = &self.rows[self.at];
        let mut out = format!("{}\n", inline(text_of(&q["question"])));
        match kind(q) {
            "choice" => {
                for (i, option) in options(q).iter().enumerate() {
                    let focus = if i == row.focus { '>' } else { ' ' };
                    let chosen = match (multiple(q), row.selected.contains(&i)) {
                        (true, true) => "[x]",
                        (true, false) => "[ ]",
                        (false, true) => "(x)",
                        (false, false) => "( )",
                    };
                    out.push_str(&format!(
                        "{focus} {chosen} {}. {} — {}\n",
                        i + 1,
                        inline(text_of(&option["label"])),
                        inline(text_of(&option["description"]))
                    ));
                }
                if !previews(q) {
                    let state = match (row.other.is_empty(), row.other_on) {
                        (true, _) => "type other to write your own answer".to_owned(),
                        (false, true) => format!("in use: {}", inline(&row.other)),
                        (false, false) => format!("set aside (other on uses it): {}", inline(&row.other)),
                    };
                    out.push_str(&format!("  Other — {state}\n"));
                }
                out.push_str(if multiple(q) {
                    "Several choices allowed: numbers toggle them.\n"
                } else if previews(q) {
                    "One choice: a number shows its preview, choose picks the focused one.\n"
                } else {
                    "One choice.\n"
                });
            }
            "number" => {
                out.push_str(&format!("Number from {} to {}", q["min"], q["max"]));
                if !q["step"].is_null() {
                    out.push_str(&format!(", in steps of {}", q["step"]));
                }
                if let Some(unit) = q["unit"].as_str() {
                    out.push_str(&format!(", in {}", inline(unit)));
                }
                if !q["defaultValue"].is_null() {
                    out.push_str(&format!(". Suggested: {} (not filled in)", q["defaultValue"]));
                }
                out.push_str(". Type the number.\n");
            }
            _ => out.push_str("Text answer: type edit to write it.\n"),
        }
        if !row.value.is_empty() {
            out.push_str(&format!("Answer: {}\n", inline(&row.value)));
        }
        if !row.notes.is_empty() {
            out.push_str(&format!("Notes: {}\n", inline(&row.notes)));
        }
        self.screen.say(out.trim_end())?;
        if !self.rows[self.at].images.is_empty() {
            self.screen.list_images(&self.rows[self.at].images)?;
        }
        if previews(q) {
            self.preview(q, false)?;
        }
        Ok(())
    }

    fn render_review(&mut self) -> Step<()> {
        self.screen.say("Review your answers")?;
        let mut open = 0;
        for (i, (q, row)) in self.questions.iter().zip(&self.rows).enumerate() {
            open += usize::from(!row.answered(q));
            self.screen.say(&format!(
                "{}. {}\n     -> {}",
                i + 1,
                inline(text_of(&q["question"])),
                inline(&row.summary(q))
            ))?;
            if !row.notes.is_empty() {
                self.screen.say(&format!("     notes: {}", inline(&row.notes)))?;
            }
            if !row.images.is_empty() {
                self.screen.list_images(&row.images)?;
            }
        }
        if open > 0 {
            self.screen
                .say(&format!("Warning: {open} unanswered. submit sends them as unanswered."))?;
        }
        self.screen.reason(self.view)?;
        let finish = if self.view["planning"] == true { ", finish" } else { "" };
        self.screen.say(&format!(
            "submit sends these answers; chat, more{finish} or cancel; a number reopens a question. Answers never approve a plan or a tool."
        ))
    }

    fn preview(&mut self, q: &Value, full: bool) -> Step<()> {
        let row = &self.rows[self.at];
        let option = &options(q)[row.focus];
        let title = format!("Preview of choice {}", row.focus + 1);
        let Some(preview) = option["preview"].as_str() else {
            return self.screen.say(&format!("{title}: none"));
        };
        let text = preview.replace("\r\n", "\n");
        let window = (!full).then_some(row.top..row.top + PAGE);
        let markdown = self.view["format"] != "html";
        self.screen.body(&title, &text, window, self.highlight && markdown)
    }

    fn act(&mut self, line: &str) -> Step<Next> {
        let (name, rest) = command(line);
        let count = self.questions.len();
        match name.as_str() {
            "" => self
                .screen
                .say("Nothing entered, nothing changed. Type help for commands.")?,
            "help" | "?" => self.screen.say(HELP)?,
            "show" => return Ok(Next::Redraw),
            "next" | ">" => {
                self.at = (self.at + 1).min(count);
                return Ok(Next::Redraw);
            }
            "back" | "<" => {
                self.at = self.at.saturating_sub(1);
                return Ok(Next::Redraw);
            }
            "review" => {
                self.at = count;
                return Ok(Next::Redraw);
            }
            "go" => return self.go(rest),
            "cancel" => return Err(End::Cancel),
            "chat" | "more" => return self.send(&name),
            "finish" if self.view["planning"] == true => return self.send("finish"),
            "finish" | "plan" if self.view["planning"] != true => {
                self.screen.say("Only available while planning.")?;
            }
            "plan" => {
                let text = text_of(&self.view["plan"]);
                if text.is_empty() {
                    self.screen.say("No plan draft yet.")?;
                } else {
                    let title = format!("Current draft {}", inline(text_of(&self.view["path"])));
                    self.screen.body(&title, text, None, self.highlight)?;
                }
            }
            "highlight" => {
                self.highlight = !self.highlight;
                let state = if self.highlight { "on" } else { "off" };
                self.screen.say(&format!("Code marks {state}."))?;
            }
            "submit" => {
                let direct = count == 1
                    && kind(&self.questions[0]) == "choice"
                    && !multiple(&self.questions[0])
                    && self.rows[0].answered(&self.questions[0]);
                if self.at == count || direct {
                    return self.send("submit");
                }
                self.at = count;
                return Ok(Next::Redraw);
            }
            _ if self.at == count && one_number(line, count).is_some() => return self.go(line),
            _ => {
                if let Some(q) = self.current()? {
                    return self.edit(q, line, &name, rest);
                }
            }
        }
        Ok(Next::Stay)
    }

    fn go(&mut self, number: &str) -> Step<Next> {
        match one_number(number, self.questions.len()) {
            Some(i) => {
                self.at = i;
                Ok(Next::Redraw)
            }
            None => {
                self.screen.say("Use: go QUESTION_NUMBER.")?;
                Ok(Next::Stay)
            }
        }
    }

    /// Build the reply, or explain which question holds something that would be lost or refused.
    fn send(&mut self, outcome: &str) -> Step<Next> {
        let mut rows = Vec::new();
        let mut size = 512;
        for (i, (q, row)) in self.questions.iter().zip(&self.rows).enumerate() {
            match row.reply(q) {
                Ok((value, bytes)) => {
                    rows.push(value);
                    size += bytes;
                }
                Err(e) => {
                    self.screen.say(&format!("Not sent: question {} {e}.", i + 1))?;
                    return Ok(Next::Stay);
                }
            }
        }
        if size > MAX_RESULT {
            self.screen
                .say("Not sent: the answers together exceed about 100,000 bytes. Shorten them; nothing was removed.")?;
            return Ok(Next::Stay);
        }
        Ok(Next::Done(json!({"outcome": outcome, "rows": rows})))
    }

    /// Commands that change only the current question.
    fn edit(&mut self, q: &Value, line: &str, name: &str, rest: &str) -> Step<Next> {
        let choice = kind(q) == "choice";
        match name {
            "skip" => {
                self.rows[self.at] = Row::default();
                self.at += 1;
                return Ok(Next::Redraw);
            }
            "clear" => return self.clear(rest),
            "attach" => {
                let attached: Vec<&Image> = self.rows.iter().flat_map(|r| &r.images).collect();
                match self.screen.attach(&attached, rest) {
                    Ok(image) => {
                        self.rows[self.at].images.push(image);
                        return Ok(Next::Redraw);
                    }
                    Err(e) => self.screen.say(&format!("Not attached: {}", inline(&e)))?,
                }
            }
            "images" => self.screen.list_images(&self.rows[self.at].images)?,
            "remove" => self.screen.remove_image(&mut self.rows[self.at].images, rest)?,
            "edit" | "e" | "\u{7}" if !choice => return self.value(q),
            "notes" | "n" if choice => {
                if let Some(text) = self.write("Notes")? {
                    self.rows[self.at].notes = text;
                    return Ok(Next::Redraw);
                }
            }
            "other" | "edit" | "e" | "\u{7}" if choice => return self.other(q, rest),
            "j" | "down" | "\u{e}" | "k" | "up" | "\u{10}" | "focus" if choice => {
                let last = options(q).len() - 1;
                let focus = self.rows[self.at].focus;
                let target = match name {
                    "focus" => one_number(rest, last + 1),
                    "j" | "down" | "\u{e}" => Some((focus + 1).min(last)),
                    _ => Some(focus.saturating_sub(1)),
                };
                match target {
                    Some(i) => return Ok(self.focus(i)),
                    None => self.screen.say("Use: focus CHOICE_NUMBER.")?,
                }
            }
            "choose" | "toggle" | "t" | "space" if choice => {
                let focused = (self.rows[self.at].focus + 1).to_string();
                return self.choose(q, if rest.is_empty() { &focused } else { rest });
            }
            "preview" | "full" | "pgdn" | "pagedown" | "pgup" | "pageup" if choice => return self.page(q, name, rest),
            _ if choice && line.chars().all(|c| "0123456789, ".contains(&*narrow(&c.to_string()))) => {
                if previews(q) {
                    match one_number(line, options(q).len()) {
                        Some(i) => return Ok(self.focus(i)),
                        None => self.screen.say("No such choice.")?,
                    }
                } else {
                    return self.choose(q, line);
                }
            }
            _ if kind(q) == "number" && narrow(line).parse::<f64>().is_ok() => return self.number(q, line),
            _ => self.screen.say(
                "Not a command here; nothing changed. Use edit, other or notes to write text, help for commands.",
            )?,
        }
        Ok(Next::Stay)
    }

    fn focus(&mut self, i: usize) -> Next {
        let row = &mut self.rows[self.at];
        row.focus = i;
        row.top = 0;
        Next::Redraw
    }

    fn choose(&mut self, q: &Value, list: &str) -> Step<Next> {
        let list = narrow(list);
        let picks: Option<Vec<usize>> = list
            .split([',', ' '])
            .filter(|s| !s.is_empty())
            .map(|s| one_number(s, options(q).len()))
            .collect();
        let picks = picks.unwrap_or_default();
        let repeated = picks.iter().enumerate().any(|(i, p)| picks[..i].contains(p));
        if picks.is_empty() || repeated || !multiple(q) && picks.len() != 1 {
            self.screen
                .say("No such choice, a repeated one, or more than one where only one is allowed. Nothing changed.")?;
            return Ok(Next::Stay);
        }
        let row = &mut self.rows[self.at];
        if multiple(q) {
            for pick in &picks {
                match row.selected.iter().position(|s| s == pick) {
                    Some(at) => {
                        row.selected.remove(at);
                    }
                    None => row.selected.push(*pick),
                }
            }
            row.selected.sort_unstable();
        } else {
            row.selected = picks.clone();
            row.other_on = false;
        }
        Ok(self.focus(picks[picks.len() - 1]))
    }

    fn other(&mut self, q: &Value, rest: &str) -> Step<Next> {
        if previews(q) {
            self.screen
                .say("This question compares previews: choose one, add notes, or use chat to say something else.")?;
            return Ok(Next::Stay);
        }
        let on = match rest.to_ascii_lowercase().as_str() {
            "" => match self.write("Other")? {
                Some(text) => {
                    self.rows[self.at].other = text;
                    true
                }
                None => return Ok(Next::Stay),
            },
            "on" if !self.rows[self.at].other.is_empty() => true,
            "off" => false,
            _ => {
                self.screen.say(
                    "Use other to write the text; other on and other off use or set aside text already written.",
                )?;
                return Ok(Next::Stay);
            }
        };
        let row = &mut self.rows[self.at];
        row.other_on = on;
        if on && !multiple(q) {
            row.selected.clear();
        }
        Ok(Next::Redraw)
    }

    /// Multiline text. Blank text never replaces an answer.
    fn write(&mut self, label: &str) -> Step<Option<String>> {
        let text = self.screen.compose(label)?.filter(|t| !t.trim().is_empty());
        match &text {
            None => self.screen.say("Unchanged. Use clear to remove text.")?,
            Some(t) if t.contains(is_unsafe) => self
                .screen
                .say("Kept, but it contains control or text-direction characters and cannot be sent as it is.")?,
            _ => {}
        }
        Ok(text)
    }

    fn value(&mut self, q: &Value) -> Step<Next> {
        if kind(q) == "number" {
            let line = self.screen.prompt("number (blank keeps the current one)")?;
            if line.is_empty() {
                self.screen.say("Unchanged.")?;
                return Ok(Next::Stay);
            }
            return self.number(q, &line);
        }
        match self.write("Answer")? {
            Some(text) => {
                self.rows[self.at].value = text;
                Ok(Next::Redraw)
            }
            None => Ok(Next::Stay),
        }
    }

    fn number(&mut self, q: &Value, line: &str) -> Step<Next> {
        let raw = narrow(line);
        if let Err(e) = check_number(q, &raw) {
            self.screen.say(&format!("{e}. Nothing changed."))?;
            return Ok(Next::Stay);
        }
        self.rows[self.at].value = raw;
        Ok(Next::Redraw)
    }

    fn clear(&mut self, what: &str) -> Step<Next> {
        let row = &mut self.rows[self.at];
        match what.to_ascii_lowercase().as_str() {
            "" => *row = Row::default(),
            "notes" => row.notes.clear(),
            "images" => row.images.clear(),
            "other" => {
                row.other.clear();
                row.other_on = false;
            }
            _ => {
                self.screen
                    .say("Use: clear, clear notes, clear other or clear images.")?;
                return Ok(Next::Stay);
            }
        }
        Ok(Next::Redraw)
    }

    fn page(&mut self, q: &Value, name: &str, rest: &str) -> Step<Next> {
        if !previews(q) {
            self.screen.say("This question has no previews.")?;
            return Ok(Next::Stay);
        }
        if name == "preview" && !rest.is_empty() {
            match one_number(rest, options(q).len()) {
                Some(i) => {
                    self.focus(i);
                }
                None => {
                    self.screen.say("No such choice.")?;
                    return Ok(Next::Stay);
                }
            }
        }
        let row = &mut self.rows[self.at];
        let lines = source_lines(text_of(&options(q)[row.focus]["preview"])).len();
        match name {
            "pgdn" | "pagedown" if row.top + PAGE < lines => row.top += PAGE,
            "pgup" | "pageup" => row.top = row.top.saturating_sub(PAGE),
            _ => {}
        }
        self.preview(q, name == "full")?;
        Ok(Next::Stay)
    }
}
