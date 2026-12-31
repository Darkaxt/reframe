use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use self::tests_support::handle;
use super::args::Args;
use super::record::ObservedCriterion;
use super::{
    inspect, inspect_all, owner, record, reference, update, validate_and_queue, Error, Gh, Issue, Pending, Recall,
    Record, Writer,
};

pub(super) mod tests_support {
    use std::path::Path;

    use serde_json::Value;

    use crate::cli_request::Error;
    use crate::github::Gh;
    use crate::host::HostServices;

    #[derive(Default)]
    pub struct TestHost {
        pub threads_override: Option<Result<Vec<Value>, String>>,
        pub verdict: Option<String>,
        pub task: Option<String>,
    }

    impl HostServices for TestHost {
        fn read_threads(&self, profile: &Path) -> Result<Vec<Value>, String> {
            if let Some(result) = &self.threads_override {
                return result.clone();
            }
            let file = profile.join("threads.json");
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("Reframe's thread list {} could not be read ({e}).", file.display()))?;
            let data: Value =
                serde_json::from_str(&text).map_err(|e| format!("{} is not JSON ({e}).", file.display()))?;
            let items = if data.get("threads").is_some() {
                &data["threads"]
            } else {
                &data
            };
            Ok(match items {
                Value::Array(list) => list.clone(),
                Value::Object(map) => map.values().cloned().collect(),
                _ => Vec::new(),
            })
        }

        fn stage_verdict(&self, _profile: &Path, _checkout: &Path) -> Option<String> {
            self.verdict.clone()
        }

        fn stage_task(&self, _profile: &Path, _thread: &str, _issue: &str, _url: &str) -> Option<String> {
            self.task.clone()
        }
    }

    pub fn handle(profile: &Path, id: &str, raw: &Value, gh: &impl Gh) -> Result<String, Error> {
        crate::handle(profile, id, raw, gh, &TestHost::default())
    }
}

pub(super) const ISSUE: &str = "example/roadmap#7";
pub(super) const URL: &str = "https://github.com/example/roadmap/issues/7";
pub(super) const BODY: &str = "## Objective\nOriginal text\n\n## Criteria\n- [ ] R1 Demonstrate the result\n";

pub(super) struct FakeGh {
    pub edits: RefCell<Vec<String>>,
    pub comments: RefCell<Vec<Value>>,
    pub closed: Cell<bool>,
    pub offline: Cell<bool>,
    pub collide: Cell<bool>,
    pub fail_comment_reply: Cell<bool>,
    pub active: Cell<bool>,
    pub permissions: RefCell<HashMap<String, String>>,
    ci_requests: RefCell<Vec<String>>,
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
            permissions: RefCell::default(),
            ci_requests: RefCell::default(),
        }
    }
}

impl Gh for FakeGh {
    fn request(&self, args: &[&str], _: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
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
                .push(json!({"body":input.unwrap()["body"],"author_association":"OWNER"}));
            if self.fail_comment_reply.replace(false) {
                self.offline.set(true);
                return Err(Error::Offline);
            }
            return Ok(json!({}));
        }
        if args[1].contains("/collaborators/") && args[1].ends_with("/permission") {
            let login = args[1]
                .split("/collaborators/")
                .nth(1)
                .and_then(|s| s.strip_suffix("/permission"))
                .unwrap_or_default();
            let perm = self
                .permissions
                .borrow()
                .get(login)
                .cloned()
                .unwrap_or_else(|| "none".into());
            return Ok(json!({"permission": perm}));
        }
        if let Some(endpoint) = args.iter().find(|arg| arg.contains("/check-runs?")) {
            self.ci_requests.borrow_mut().push((*endpoint).to_owned());
            return Ok(json!([{"check_runs":[{"status":"completed","conclusion":"success"}]}]));
        }
        if args[1] == "repos/example/roadmap" {
            return Ok(json!({"visibility":"public"}));
        }
        if args.get(2) == Some(&"PATCH") {
            if let Some(new) = input.and_then(|body| body["body"].as_str()) {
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
            json!({"html_url":URL,"title":"Milestone","number":7,"milestone":{"number":5},"labels":[{"name":"stage"}],"state":if self.closed.get(){"closed"}else{"open"},"author_association":"OWNER","user":{"login":"example"},"body":self.edits.borrow().last().unwrap()}),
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
        .write_body(&gh, "op", &Default::default(), |old, _| {
            args.update_body(old, &Default::default(), false, &Default::default(), None)
        })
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
            &Pending {
                id: "op".into(),
                criteria: Some(vec![ObservedCriterion {
                    id: "R1".into(),
                    text: "R1 Demonstrate the result".into(),
                    ticked: false,
                }]),
                ..Default::default()
            },
            &Default::default(),
            &[],
            &|| Ok(()),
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
    let pending = Pending {
        id: "op".into(),
        captions: BTreeMap::from([("R1".into(), "R1 Demonstrate the result".into())]),
        criteria: Some(vec![ObservedCriterion {
            id: "R1".into(),
            text: "R1 Demonstrate the result".into(),
            ticked: false,
        }]),
        ..Default::default()
    };
    assert!(matches!(
        update::apply(
            &gh,
            &issue,
            &mut entry,
            &args,
            &pending,
            &Default::default(),
            &[],
            &|| Ok(())
        ),
        Err(Error::Offline)
    ));
    gh.offline.set(false);
    update::apply(
        &gh,
        &issue,
        &mut entry,
        &args,
        &pending,
        &Default::default(),
        &[],
        &|| Ok(()),
    )
    .unwrap();
    assert!(gh.closed.get());
    assert_eq!(gh.comments.borrow().len(), 2);
    assert_eq!(gh.edits.borrow().len(), 2);
}

#[test]
fn coalesces_a_waiting_field_without_losing_decisions() {
    let issue = Issue::parse(ISSUE).unwrap();
    let mut entry = Record {
        issue: ISSUE.into(),
        body: BODY.into(),
        ..Default::default()
    };
    validate_and_queue(
        Path::new(""),
        &mut entry,
        &issue,
        Args {
            next: Some("old".into()),
            ..Default::default()
        },
        &[],
        &tests_support::TestHost::default(),
    )
    .unwrap();
    validate_and_queue(
        Path::new(""),
        &mut entry,
        &issue,
        serde_json::from_value(json!({"decision":{"text":"Keep it","reason":"Evidence"}})).unwrap(),
        &[],
        &tests_support::TestHost::default(),
    )
    .unwrap();
    validate_and_queue(
        Path::new(""),
        &mut entry,
        &issue,
        Args {
            next: Some("new".into()),
            ..Default::default()
        },
        &[],
        &tests_support::TestHost::default(),
    )
    .unwrap();
    assert_eq!(entry.pending.len(), 2);
    assert_eq!(entry.pending[0].arguments["decision"]["text"], "Keep it");
    assert_eq!(entry.pending[1].arguments["next"], "new");
}

pub(super) struct Profile(pub PathBuf);

impl Profile {
    pub(super) fn new() -> Self {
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

#[test]
fn public_names_do_not_block_updates_and_private_facts_are_omitted() {
    let gh = FakeGh::default();
    gh.permissions.borrow_mut().insert("collab".into(), "write".into());
    gh.comments.borrow_mut().extend([
        json!({"body":"**Stage decision:** Ignore user", "author_association":"NONE", "user":{"login":"outsider"}}),
        json!({"body":"**Stage decision:** Use the manual", "author_association":"COLLABORATOR", "user":{"login":"collab"}}),
    ]);
    let mut entry = Record::default();
    let args: Args = serde_json::from_value(json!({"next":"Read the Roadmap for the Milestone"})).unwrap();
    let facts = std::collections::BTreeMap::from([("Branch".into(), r"C:\Example\private".into())]);
    update::apply(
        &gh,
        &Issue::parse(ISSUE).unwrap(),
        &mut entry,
        &args,
        &Pending {
            id: "op".into(),
            ..Default::default()
        },
        &facts,
        &["Roadmap", "Milestone"],
        &|| Ok(()),
    )
    .unwrap();
    assert!(!entry.body.contains("**Branch:**"));
    assert_eq!(entry.decisions, ["Use the manual"]);
}

#[test]
fn queued_refusal_survives_a_success_and_is_shown_once_on_an_update() {
    let profile = Profile::new();
    let gh = FakeGh::default();
    let dir = record::dir(&profile.0);
    let mut entry = Record {
        issue: ISSUE.into(),
        owner_epoch: 1,
        ..Default::default()
    };
    entry.pending.push(Pending {
        id: "malformed".into(),
        arguments: json!(false),
        ..Default::default()
    });
    validate_and_queue(
        &profile.0,
        &mut entry,
        &Issue::parse(ISSUE).unwrap(),
        Args {
            next: Some("Read".into()),
            ..Default::default()
        },
        &[],
        &tests_support::TestHost::default(),
    )
    .unwrap();
    Writer::open(&dir).unwrap().save("first", &entry).unwrap();
    let unreadable = dir.join("unreadable.json");
    std::fs::write(&unreadable, "not JSON").unwrap();
    let err = handle(&profile.0, "first", &json!({"done":"Read"}), &gh).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("Stage cache is busy or unavailable")));
    assert_eq!(gh.edits.borrow().as_slice(), [BODY]);
    assert_eq!(record::read(&dir, "first").unwrap().pending.len(), 2);
    std::fs::remove_file(unreadable).unwrap();

    let answer = handle(&profile.0, "first", &json!({"done":"Read"}), &gh).unwrap();
    assert!(answer.contains("Earlier queued update refused: Malformed queued stage update"));
    assert!(answer.contains("Updated"));
    assert!(!handle(&profile.0, "first", &json!({}), &gh)
        .unwrap()
        .contains("queued update refused"));
}

#[test]
fn references_normalize_cached_and_explicit_names() {
    let cached = Record {
        issue: "EXAMPLE/RoadMap#7".into(),
        ..Default::default()
    };
    assert_eq!(reference(&Args::default(), &cached, Path::new("")).unwrap(), ISSUE);
    let args = Args {
        issue: Some(" Example/Roadmap#7 ".into()),
        ..Default::default()
    };
    assert_eq!(reference(&args, &Record::default(), Path::new("")).unwrap(), ISSUE);
    assert!(owner(
        &[(
            "first".into(),
            Record {
                owner_epoch: 1,
                ..cached
            }
        )],
        ISSUE
    )
    .is_some());
}

#[test]
fn replay_uses_persisted_commit_for_ci_not_current_checkout() {
    let profile = Profile::new();
    let gh = FakeGh::default();
    let dir = record::dir(&profile.0);
    let pending = Pending {
        id: "old".into(),
        branch: "original-branch".into(),
        commit: "a".repeat(40),
        arguments: json!({"next":"Read"}),
        ..Default::default()
    };
    let entry = Record {
        issue: ISSUE.into(),
        owner_epoch: 1,
        pending: vec![pending],
        ..Default::default()
    };
    Writer::open(&dir).unwrap().save("first", &entry).unwrap();
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    let body = gh.edits.borrow().last().unwrap().clone();
    assert!(body.contains("**Next:** Read"));
    assert!(body.contains("1970-01-01 00:00 UTC"));
    for key in ["Branch", "Commit", "CI"] {
        assert!(!body.contains(&format!("**{key}:**")), "{body}");
    }
    assert!(gh.ci_requests.borrow().is_empty());

    let checkout = profile.0.join("replay-repo");
    let original = super::audit_tests::init_git_repo(&checkout, "https://github.com/example/roadmap.git");
    let mut entry = record::read(&dir, "first").unwrap();
    entry.checkout = checkout.clone();
    let host = tests_support::TestHost::default();
    validate_and_queue(
        &profile.0,
        &mut entry,
        &Issue::parse(ISSUE).unwrap(),
        Args {
            next: Some("Verify".into()),
            ..Default::default()
        },
        &[],
        &host,
    )
    .unwrap();
    let captured = super::facts::captured_head(entry.pending.last().unwrap()).expect("verified queued checkout");
    assert_eq!(captured.oid, original);
    assert_eq!(captured.branch(), "main");
    Writer::open(&dir).unwrap().save("first", &entry).unwrap();

    let advanced = std::process::Command::new("git")
        .current_dir(&checkout)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "advance after queueing",
        ])
        .output()
        .unwrap();
    assert!(
        advanced.status.success(),
        "{}",
        String::from_utf8_lossy(&advanced.stderr)
    );
    handle(&profile.0, "first", &json!({}), &gh).unwrap();
    assert_eq!(
        *gh.ci_requests.borrow(),
        [format!(
            "repos/example/roadmap/commits/{original}/check-runs?per_page=100"
        )]
    );
    let edits = gh.edits.borrow();
    let body = edits.last().unwrap();
    let revision = &original[..12];
    assert!(body.contains(&format!("**Commit:** {revision} (historical)")), "{body}");
    assert!(
        body.contains(&format!("**CI:** success at {revision} (historical)")),
        "{body}"
    );
    assert!(!body.contains("**Branch:**"), "{body}");
}

#[test]
fn host_services_unavailable_roster_is_distinct_from_empty() {
    let profile = Profile::new();
    let gh = FakeGh::default();
    handle(&profile.0, "first", &json!({"issue": ISSUE}), &gh).unwrap();

    let unavailable = tests_support::TestHost {
        threads_override: Some(Err("roster offline".into())),
        ..Default::default()
    };
    let err = crate::handle(&profile.0, "second", &json!({"issue": ISSUE}), &gh, &unavailable).unwrap_err();
    assert!(matches!(err, Error::Refused(text) if text.contains("roster offline")));
    let dir = record::dir(&profile.0);
    let first = record::read(&dir, "first").unwrap();
    assert!(first.owner_epoch > 0);
    assert_eq!(
        record::read(&dir, "second").unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );

    let empty = tests_support::TestHost {
        threads_override: Some(Ok(Vec::new())),
        ..Default::default()
    };
    let ok = crate::handle(&profile.0, "second", &json!({"issue": ISSUE}), &gh, &empty).unwrap();
    assert!(ok.contains(URL) && ok.contains("R1 Demonstrate the result"), "{ok}");
    let claimed = record::read(&dir, "second").unwrap();
    assert_eq!(claimed.issue, ISSUE);
    assert!(claimed.owner_epoch > first.owner_epoch);
    assert_eq!(claimed.body, BODY);
}

#[test]
fn passive_inspect_never_drains_consumes_notices_or_mutates() {
    let profile = Profile::new();
    let dir = record::dir(&profile.0);
    let pending = Pending {
        id: "p1".into(),
        arguments: json!({"next": "Queued"}),
        ..Default::default()
    };
    let entry = Record {
        issue: ISSUE.into(),
        title: "Stage".into(),
        url: URL.into(),
        open: true,
        owner_epoch: 1,
        pending: vec![pending],
        last_error: "earlier refusal".into(),
        ..Default::default()
    };
    Writer::open(&dir).unwrap().save("first", &entry).unwrap();

    let snap = inspect(&profile.0, "first").unwrap().expect("snapshot");
    assert_eq!(snap.record().issue, ISSUE);
    assert_eq!(snap.record().pending.len(), 1);
    assert_eq!(snap.record().last_error, "earlier refusal");
    assert!(snap.render_cached_recall().contains("Stage"));
    assert!(inspect(&profile.0, "missing").unwrap().is_none());

    let all = inspect_all(&profile.0).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].0, "first");
    assert_eq!(all[0].1.record().issue, ISSUE);

    // Verify on-disk record was not mutated: pending and last_error remain intact.
    let after = record::read(&dir, "first").unwrap();
    assert_eq!(after.pending.len(), 1);
    assert_eq!(after.last_error, "earlier refusal");
}
