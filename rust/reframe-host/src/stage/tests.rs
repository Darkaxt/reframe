use std::cell::{Cell, RefCell};

use serde_json::json;

use super::*;

const ISSUE: &str = "example/roadmap#7";
const URL: &str = "https://github.com/example/roadmap/issues/7";
const BODY: &str = "## Objective\nOriginal text\n\n## Criteria\n- [ ] R1 Demonstrate the result\n";

struct FakeGh {
    edits: RefCell<Vec<String>>,
    comments: RefCell<Vec<Value>>,
    closed: Cell<bool>,
    offline: Cell<bool>,
    collide: Cell<bool>,
    fail_comment_reply: Cell<bool>,
    active: Cell<bool>,
}

impl Default for FakeGh {
    fn default() -> Self {
        Self {
            edits: RefCell::new(vec![BODY.into()]),
            comments: RefCell::default(),
            closed: Cell::default(),
            offline: Cell::default(),
            collide: Cell::default(),
            fail_comment_reply: Cell::default(),
            active: Cell::default(),
        }
    }
}

impl Gh for FakeGh {
    fn json(&self, args: &[&str], _: Option<&Path>) -> Result<Value, Error> {
        if self.offline.get() {
            return Err(Error::Offline);
        }
        if args[1] == "graphql" {
            let nodes = self
                .edits
                .borrow()
                .iter()
                .rev()
                .map(|text| json!({"diff":text}))
                .collect::<Vec<_>>();
            return Ok(json!({"data":{"repository":{"issue":{"userContentEdits":{"nodes":nodes}}}}}));
        }
        if args.iter().any(|arg| arg.contains("?labels=")) {
            return Ok(if self.active.get() {
                json!([[{"number":8,"html_url":"https://github.com/example/roadmap/issues/8"}]])
            } else {
                json!([[]])
            });
        }
        if args.iter().any(|arg| arg.ends_with("/comments?per_page=100")) {
            return Ok(json!([*self.comments.borrow()]));
        }
        if args.get(3).is_some_and(|arg| arg.ends_with("/comments")) {
            self.comments
                .borrow_mut()
                .push(json!({"body":args[5].strip_prefix("body=").unwrap()}));
            if self.fail_comment_reply.replace(false) {
                self.offline.set(true);
                return Err(Error::Offline);
            }
            return Ok(json!({}));
        }
        if args[1] == "repos/example/roadmap" {
            return Ok(json!({"visibility":"public"}));
        }
        if args.get(2) == Some(&"PATCH") {
            if let Some(new) = args.iter().find_map(|arg| arg.strip_prefix("body=")) {
                let mut edits = self.edits.borrow_mut();
                if self.collide.replace(false) {
                    let outside = edits.last().unwrap().replace("Original text", "Outside text");
                    edits.push(outside);
                }
                edits.push(new.into());
            }
            if args.contains(&"state=closed") {
                self.closed.set(true);
            }
            return Ok(json!({}));
        }
        assert_eq!(args[1], "repos/example/roadmap/issues/7");
        Ok(
            json!({"html_url":URL,"title":"Milestone","number":7,"milestone":{"number":5},"labels":[{"name":"stage"}],"state":if self.closed.get(){"closed"}else{"open"},"body":self.edits.borrow().last().unwrap()}),
        )
    }
}

#[test]
fn preserves_an_outside_edit_landed_between_get_and_patch() {
    let gh = FakeGh::default();
    gh.collide.set(true);
    let issue = Issue::parse(ISSUE).unwrap();
    let args: Args = serde_json::from_value(json!({"next":"Implement"})).unwrap();
    let body = issue
        .write_body(&gh, "op", |old, _| args.update_body(old, &Default::default()))
        .unwrap();
    assert!(body.contains("Outside text"));
    assert!(body.contains("**Next:** Implement"));
    assert_eq!(gh.edits.borrow().len(), 4);
}

#[test]
fn refuses_leaks_active_conflicts_and_unmet_criteria_before_writing() {
    let gh = FakeGh::default();
    gh.active.set(true);
    let issue = Issue::parse(ISSUE).unwrap();
    for (input, message) in [
        (json!({"next":"Read dev@example.invalid"}), "Next"),
        (json!({"status":"active"}), "/issues/8"),
        (json!({"status":"done"}), "R1"),
    ] {
        let error = update::apply(
            &gh,
            &issue,
            &mut Record::default(),
            &serde_json::from_value(input).unwrap(),
            "op",
            &Default::default(),
            &[],
        )
        .unwrap_err();
        assert!(matches!(error, Error::Refused(text) if text.contains(message)));
    }
    assert_eq!(gh.edits.borrow().len(), 1);
}

#[test]
fn retry_does_not_duplicate_a_comment_whose_reply_was_lost() {
    let gh = FakeGh::default();
    gh.fail_comment_reply.set(true);
    let issue = Issue::parse(ISSUE).unwrap();
    let args: Args = serde_json::from_value(json!({"decision":{"text":"Reuse existing score","reason":"already measured"}, "met":{"R1":"verified with a synthetic case"},"status":"done"})).unwrap();
    let mut entry = Record::default();
    assert!(matches!(
        update::apply(&gh, &issue, &mut entry, &args, "op", &Default::default(), &[]),
        Err(Error::Offline)
    ));
    gh.offline.set(false);
    update::apply(&gh, &issue, &mut entry, &args, "op", &Default::default(), &[]).unwrap();
    assert!(gh.closed.get());
    assert_eq!(gh.comments.borrow().len(), 2);
    assert_eq!(gh.edits.borrow().len(), 2);
}

#[test]
fn coalesces_a_waiting_field_without_losing_decisions() {
    let mut entry = Record::default();
    enqueue(
        &mut entry,
        Args {
            next: Some("old".into()),
            ..Default::default()
        },
    )
    .unwrap();
    enqueue(
        &mut entry,
        serde_json::from_value(json!({"decision":{"text":"Keep it","reason":"Evidence"}})).unwrap(),
    )
    .unwrap();
    enqueue(
        &mut entry,
        Args {
            next: Some("new".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(entry.pending.len(), 2);
    assert_eq!(entry.pending[0].arguments["decision"]["text"], "Keep it");
    assert_eq!(entry.pending[1].arguments["next"], "new");
}

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).unwrap();
        let dir = std::env::temp_dir().join(format!("stage-fixture-{:x}", u64::from_ne_bytes(bytes)));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("threads.json"),
            json!({"threads":[{"id":"first","name":"Atlas"},{"id":"second","name":"Map"}]}).to_string(),
        )
        .unwrap();
        Self(dir)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn handover_changes_writer_and_compaction_target() {
    let profile = Profile::new();
    let gh = FakeGh::default();
    let recall = Recall::new(profile.0.clone());
    let compact = json!({"source":"compact"});
    assert!(recall.answer("first", "SessionStart", &compact).is_none());
    handle(&profile.0, "first", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(recall
        .answer("first", "SessionStart", &json!({"source":"resume"}))
        .is_none());
    let note = recall.answer("first", "SessionStart", &compact).unwrap();
    assert!(note["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains(URL));
    let read = handle(&profile.0, "second", &json!({"issue":ISSUE}), &gh).unwrap();
    assert!(read.contains("Atlas owns"));
    handle(&profile.0, "second", &json!({"issue":ISSUE,"take_over":true}), &gh).unwrap();
    assert!(recall.answer("first", "SessionStart", &compact).is_none());
    assert!(recall.answer("second", "SessionStart", &compact).is_some());
    let error = handle(&profile.0, "first", &json!({"next":"Implement"}), &gh).unwrap_err();
    assert!(matches!(error, Error::Refused(text) if text.contains("Map owns")));
}

#[test]
fn next_tool_call_drains_persisted_offline_updates_after_reopen() {
    let profile = Profile::new();
    let gh = FakeGh::default();
    gh.offline.set(true);
    let answer = handle(
        &profile.0,
        "first",
        &json!({"issue":ISSUE,"next":"Original","decision":{"text":"Keep notes","reason":"Continuity"}}),
        &gh,
    )
    .unwrap();
    assert!(answer.contains("queued"));
    handle(&profile.0, "first", &json!({"next":"Replacement"}), &gh).unwrap();
    gh.offline.set(false);
    let note = handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert!(note.contains("Replacement"));
    assert!(note.contains("Keep notes"));
    assert!(gh
        .edits
        .borrow()
        .iter()
        .all(|body| !body.contains("**Next:** Original")));
    assert_eq!(gh.comments.borrow().len(), 1);
    assert!(record::read(&record::dir(&profile.0), "first")
        .unwrap()
        .pending
        .is_empty());
}
