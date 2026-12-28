//! Scripted input through the real view loops. No console, model or profile is used.
use super::*;
use serde_json::json;
use std::collections::VecDeque;

#[derive(Default)]
struct Script {
    /// `true` marks input that was already waiting (pasted) when the next prompt opens.
    input: VecDeque<(bool, String)>,
    output: String,
}
impl Terminal for Script {
    fn write(&mut self, text: &str) -> Result<(), String> {
        self.output.push_str(text);
        Ok(())
    }
    fn discard_pending(&mut self) -> Result<(), String> {
        while self.input.front().is_some_and(|(pasted, _)| *pasted) {
            self.input.pop_front();
        }
        Ok(())
    }
    fn line(&mut self) -> Result<Option<String>, String> {
        Ok(self.input.pop_front().map(|(_, line)| line))
    }
}

type View = fn(&mut Screen, &Value) -> Step<Value>;

fn drive(run: View, view: &Value, root: &Path, input: &[&str]) -> (Value, String) {
    let mut script = Script {
        input: input
            .iter()
            .map(|l| {
                l.strip_prefix("PASTED:")
                    .map_or((false, l.to_string()), |p| (true, p.into()))
            })
            .collect(),
        ..Default::default()
    };
    let mut screen = Screen {
        terminal: &mut script,
        root: root.into(),
        provider: view["provider"].as_str().unwrap().into(),
    };
    let reply = finish(run(&mut screen, view)).unwrap();
    assert!(
        script.input.is_empty(),
        "unused input after {reply}: {:?}",
        script.input
    );
    (reply, script.output)
}
fn ask(view: &Value, input: &[&str]) -> (Value, String) {
    drive(ask::run, view, Path::new("."), input)
}
fn review(view: &Value, input: &[&str]) -> (Value, String) {
    drive(review::run, view, Path::new("."), input)
}

fn choice(question: &str, multi: bool) -> Value {
    json!({"question":question,"header":"Pick","multiSelect":multi,"options":[
        {"label":"A","description":"First"},{"label":"B","description":"Second"},{"label":"C","description":"Third"}]})
}
fn batch(questions: Value) -> Value {
    json!({"questions":questions,"planning":false,"provider":"gemini","format":"markdown","path":"session://plan.md",
        "plan":"draft\n","highlight":true,"reason":"Only you can answer."})
}
fn proposal(plan: &str) -> Value {
    json!({"action":"review","plan":plan,"path":"session://plan.md","provider":"gemini","author":"model-x",
        "allowedPrompts":[{"tool":"Bash","prompt":"run tests"}],"canClear":false,"usedPercent":41,"edited":false,"reason":null})
}

#[test]
fn planning_question_shows_the_empty_draft_path_on_entry_and_on_request() {
    let mut view = batch(json!([choice("Which?", false)]));
    view["plan"] = json!("");
    assert!(!ask(&view, &["cancel"]).1.contains("session://plan.md"));
    view["planning"] = json!(true);
    let (answer, output) = ask(&view, &["plan", "cancel"]);
    let header = "Planning: session://plan.md — No plan draft yet.";
    assert!(answer.is_null());
    assert_eq!(output.matches(header).count(), 2);
    assert!(output.find(header).unwrap() < output.find("Which?").unwrap());
}

#[test]
fn single_choice_sends_only_on_submit_and_blank_or_eof_never_answers() {
    let view = batch(json!([choice("Which?", false)]));
    assert_eq!(
        ask(&view, &["", "\u{FF12}", "submit"]).0,
        json!({"outcome":"submit","rows":[{"selected":[1]}]})
    );
    assert_eq!(ask(&view, &["2"]).0, Value::Null);
    assert_eq!(ask(&view, &["2", "cancel"]).0, Value::Null);
    // An unanswered direct submit opens the review instead of sending.
    let (reply, output) = ask(&view, &["submit", "submit"]);
    assert_eq!(reply, json!({"outcome":"submit","rows":[null]}));
    assert!(output.contains("Warning: 1 unanswered"));
    // Finishing the plan is not offered outside plan mode.
    assert_eq!(ask(&view, &["finish", "cancel"]).0, Value::Null);
}

#[test]
fn batch_keeps_drafts_across_navigation_and_validates_each_kind() {
    let mut view = batch(json!([
        choice("Several?", true),
        choice("One?", false),
        {"question":"Name?","header":"Name","kind":"text"},
        {"question":"Size?","header":"Size","kind":"number","min":0.0,"max":1.0,"step":0.1,"defaultValue":0.3}
    ]));
    view["planning"] = json!(true);
    let (reply, output) = ask(
        &view,
        &[
            "1,3",
            "1,1",
            "9",
            "other",
            "own",
            "text",
            ".",
            "next",
            "other",
            "mine",
            ".",
            "2",
            "next",
            "edit",
            "submit",
            "..",
            ".",
            "next",
            "0.25",
            "2",
            "back",
            "next",
            "review",
            "4",
            "\u{FF10}.4",
            "go 1",
            "3",
            "submit",
            "finish",
        ],
    );
    assert_eq!(
        reply,
        json!({"outcome":"finish","rows":[
            {"selected":[0],"other":"own\ntext"},{"selected":[1]},{"value":"submit\n."},{"value":"0.4"}]})
    );
    assert!(output.contains("Suggested: 0.3 (not filled in)"));
    // The suggestion is never an answer.
    assert_eq!(
        ask(&view, &["review", "chat"]).0,
        json!({"outcome":"chat","rows":[null,null,null,null]})
    );
}

#[test]
fn previews_need_an_explicit_choice_and_notes_are_not_an_answer() {
    let long: String = (1..=45).map(|i| format!("row{i}\n")).collect();
    let mut q = choice("Layout?", false);
    q["options"][0]["preview"] = json!(format!("````rust\n```\n\u{1b}[2J\n````\n{long}"));
    let view = batch(json!([q]));
    let (reply, output) = ask(
        &view,
        &[
            "pgdn", "full", "other", "2", "notes", "why", ".", "submit", "submit", "back", "choose", "k", "submit",
        ],
    );
    assert_eq!(
        reply,
        json!({"outcome":"submit","rows":[{"selected":[1],"notes":"why"}]})
    );
    assert!(output.contains("lines 1-20 of 49") && output.contains("lines 21-40 of 49") && output.contains("row45"));
    assert!(output.contains("Preview of choice 2: none"));
    assert!(
        output.contains("   2» ```") && output.contains("   5| row1"),
        "long fence marks"
    );
    assert!(output.contains("Not sent: question 1 has notes or images but no answer"));
    assert!(!output.contains('\u{1b}'));
}

#[test]
fn images_are_checked_retained_and_sent_only_when_submitted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a b.png"), b"\x89PNG\r\n\x1a\n1234").unwrap();
    std::fs::write(dir.path().join("c.gif"), b"GIF89a1234").unwrap();
    std::fs::write(dir.path().join("d.txt"), b"text").unwrap();
    let view = batch(json!([choice("One?", false), choice("Two?", false)]));
    let start = [
        "attach a b.png",
        "attach \"a b.png\"",
        "remove 1",
        "attach c.gif",
        "attach d.txt",
        "attach ../x.png",
        "next",
    ];
    let (reply, output) = drive(ask::run, &view, dir.path(), &[&start[..], &["more"]].concat());
    assert_eq!(reply["outcome"], "more");
    assert_eq!(reply["rows"][0]["images"].as_array().unwrap().len(), 1);
    assert_eq!(reply["rows"][0]["selected"], json!([]));
    assert!(reply["rows"][1].is_null());
    assert_eq!(output.matches("Not attached").count(), 3);
    assert_eq!(
        drive(ask::run, &view, dir.path(), &[&start[..], &["cancel"]].concat()).0,
        Value::Null
    );

    // A plan accepts images only with a revision request.
    let (reply, output) = drive(
        review::run,
        &proposal("Step\n"),
        dir.path(),
        &["attach a b.png", "approve", "leave", "revise"],
    );
    assert_eq!(reply["outcome"], "revise");
    assert_eq!(reply["images"].as_array().unwrap().len(), 1);
    assert_eq!(output.matches("Nothing decided").count(), 2);
}

#[test]
fn oversize_answers_stay_editable_instead_of_being_refused_after_sending() {
    let view = batch(json!([{"question":"Name?","header":"Name","kind":"text"}]));
    let frame =
        "User has answered your questions: \"Name?\"=\"\". You can now continue with the user's answers in mind.";
    let fits = "x".repeat(100_000 - frame.len());
    let cjk = "\u{6F22}".repeat(34_000);
    for text in [&fits, &cjk] {
        assert_eq!(
            ask(&view, &["edit", text, ".", "submit", "submit"]).0["rows"][0]["value"],
            text.as_str()
        );
    }
    let long = format!("{fits}x");
    let (reply, output) = ask(
        &view,
        &[
            "edit", &long, ".", "submit", "submit", "back", "edit", "short", ".", "submit", "submit",
        ],
    );
    assert_eq!(reply["rows"][0]["value"], "short");
    assert!(output.contains("Not sent: Answers exceed the tool result limit: 100001 of 100000"));
}

#[test]
fn plan_decisions_are_explicit_and_pasted_text_never_approves() {
    let view = proposal("Step\n\n--- end ---\n\u{1b}[2J");
    let (reply, output) = review(&view, &["approve", "cancel"]);
    assert_eq!(reply, Value::Null);
    assert!(output.contains("Nothing decided: line 4 contains control") && !output.contains('\u{1b}'));
    let view = proposal("Step\n\n--- end ---\n");
    let (reply, output) = review(&view, &["", "yes", "revise", "approve-clear", "approve now", "approve"]);
    assert_eq!(reply, json!({"outcome":"approve"}));
    assert!(output.contains("   1| Step\n   2| \n   3| --- end ---\n"));
    assert!(output.contains("Bash: run tests") && output.contains("changes no tool privileges"));

    // The dot inside a paste ends the entry; the rest of that paste must not become a decision.
    let pasted = ["feedback", "approve", "PASTED:.", "PASTED:approve", "PASTED:leave"];
    assert_eq!(review(&view, &pasted).0, Value::Null);
    let revise = [&pasted[..], &["revise"]].concat();
    assert_eq!(
        review(&view, &revise).0,
        json!({"outcome":"revise","feedback":"approve"})
    );

    assert_eq!(review(&view, &["leave"]).0, json!({"outcome":"leave"}));
    assert_eq!(review(&view, &["cancel"]).0, Value::Null);
    let (reply, output) = review(&proposal(" \n"), &["approve", "leave"]);
    assert_eq!(reply, json!({"outcome":"leave"}));
    assert!(output.contains("nothing to approve"));

    let mut clearable = view.clone();
    clearable["canClear"] = json!(true);
    let (reply, output) = review(&clearable, &["feedback", "go", ".", "approve-clear"]);
    assert_eq!(reply, json!({"outcome":"clear","feedback":"go"}));
    assert!(output.contains("41% of the context"));
}

#[test]
fn edited_plan_is_only_saved_and_an_unsaved_draft_is_not_lost_by_a_decision() {
    let view = proposal("one\ntwo\n\n");
    let (reply, output) = review(
        &view,
        &[
            "edit 2", "2a", "..", ".", "approve", "leave", "cancel", "insert 1", "zero", ".", "delete 5", "save",
        ],
    );
    assert_eq!(reply, json!({"outcome":"save","plan":"zero\none\n2a\n.\n"}));
    assert_eq!(output.matches("Nothing decided: you have unsaved edits").count(), 2);

    let mut editor = view.clone();
    editor["action"] = json!("edit");
    let big = "x".repeat(40 * 1024);
    let (reply, output) = review(
        &editor,
        &[
            "approve", "save", "append", &big, ".", "save", "edit 4", "ok", ".", "save",
        ],
    );
    assert_eq!(reply, json!({"outcome":"save","plan":"one\ntwo\n\nok\n"}));
    assert!(output.contains("limit is 32768"));
    assert_eq!(review(&editor, &["edit", "lost at end of input"]).0, Value::Null);
    // An unterminated last line stays unterminated.
    assert_eq!(
        review(&proposal("a\nb"), &["edit 2", "c", ".", "save"]).0["plan"],
        "a\nc"
    );
}

#[test]
fn an_undone_edit_still_invalidates_the_review_of_a_decision() {
    let mut view = proposal("one\ntwo\n");
    view["auditSettings"] = json!({"effective":"manual"});
    view["auditReport"] = json!("reviewed");
    let invalid = json!({"outcome":"invalidate"});
    let (reply, output) = review(&view, &["append", "x", ".", "discard"]);
    assert_eq!(reply, invalid);
    assert!(output.contains("--- Advisory findings") && output.contains("--- Outdated advisory findings"));
    assert_eq!(review(&view, &["append", "x", ".", "delete 3"]).0, invalid);
    // Typing the same line again, or discarding nothing, changes nothing.
    assert_eq!(
        review(&view, &["edit 1", "one", ".", "discard", "approve"]).0,
        json!({"outcome":"approve"})
    );
    // Feedback is not dropped by the invalidation: it waits, and is still sent with a decision.
    let kept = ["feedback", "why", ".", "append", "x", ".", "discard"];
    assert_eq!(review(&view, &[&kept[..], &["feedback clear"]].concat()).0, invalid);
    assert_eq!(
        review(&view, &[&kept[..], &["revise"]].concat()).0,
        json!({"outcome":"revise","feedback":"why"})
    );
    // /plan open has no decision to invalidate.
    view["action"] = json!("edit");
    assert_eq!(review(&view, &["append", "x", ".", "discard", "cancel"]).0, Value::Null);
}

#[test]
fn a_failed_save_restores_the_draft_and_shows_the_error() {
    for action in ["review", "edit"] {
        let mut view = proposal("one\n");
        view["action"] = json!(action);
        view["draft"] = json!("one\nmine\n");
        view["saveError"] = json!("Disk full\u{1b}");
        let (reply, output) = review(&view, &["cancel", "save"]);
        assert_eq!(reply, json!({"outcome":"save","plan":"one\nmine\n"}));
        assert!(output.contains("UNSAVED EDITS") && output.contains("2| mine"));
        assert!(output.contains("Not saved: Disk full\\u{1b}. Your unsaved draft") && !output.contains('\u{1b}'));
        assert!(output.contains("You have unsaved edits"));
    }
    let mut view = proposal("one\n");
    view["draft"] = json!("one\nmine\n");
    assert_eq!(review(&view, &["discard"]).0, json!({"outcome":"invalidate"}));
}

#[test]
fn direction_marks_are_refused_in_a_plan() {
    for mark in ['\u{061C}', '\u{200E}', '\u{200F}', '\u{202E}'] {
        let line = format!("a{mark}b");
        let (reply, output) = review(
            &proposal("one\n"),
            &["edit 1", &line, ".", "save", "edit 1", "ab", ".", "save"],
        );
        assert_eq!(reply, json!({"outcome":"save","plan":"ab\n"}));
        assert!(output.contains("Not saved: line 1 contains control or text-direction"));
        assert_eq!(review(&proposal(&line), &["approve", "cancel"]).0, Value::Null);
    }
}

#[test]
fn a_sent_review_announces_its_own_cancellation() {
    let mut view = json!({"action":"audit-preview","provider":"chatgpt","author":"m","role":"reviewer",
        "packet":"{}","automatic":true,"attempt":1});
    // Input from before the notice is dropped, so it cannot cancel.
    let (reply, output) = review(&view, &["PASTED:\u{1b}"]);
    assert_eq!(reply, json!({"outcome":"send"}));
    assert!(output.contains("Press Esc to cancel only this review"));
    view["automatic"] = json!(false);
    assert_eq!(review(&view, &["send"]).0, json!({"outcome":"send"}));
    let (reply, output) = review(&view, &["no"]);
    assert_eq!(reply, Value::Null);
    assert!(!output.contains("Press Esc"));
}

#[test]
fn only_a_pressed_escape_key_cancels() {
    use windows_sys::Win32::System::Console::{INPUT_RECORD, KEY_EVENT, MOUSE_EVENT};
    let record = |kind: u32, down: i32, key: u16| {
        // SAFETY: plain data for which zero is valid.
        let mut record: INPUT_RECORD = unsafe { std::mem::zeroed() };
        record.EventType = kind as u16;
        record.Event.KeyEvent.bKeyDown = down;
        record.Event.KeyEvent.wVirtualKeyCode = key;
        record
    };
    assert!(is_escape(&record(KEY_EVENT, 1, 27)));
    assert!(!is_escape(&record(KEY_EVENT, 0, 27)));
    assert!(!is_escape(&record(KEY_EVENT, 1, 65)));
    assert!(!is_escape(&record(MOUSE_EVENT, 1, 27)));
}

#[test]
fn entering_plan_mode_needs_the_named_command() {
    let view = json!({"action":"enter","plan":"","provider":"gemini"});
    assert_eq!(review(&view, &["", "yes", "enter"]).0, json!({"outcome":"enter"}));
    assert_eq!(review(&view, &["decline"]).0, json!({"outcome":"decline"}));
    assert_eq!(review(&view, &["cancel"]).0, Value::Null);
    assert_eq!(review(&view, &[]).0, Value::Null);
}
