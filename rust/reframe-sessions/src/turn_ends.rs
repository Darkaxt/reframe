//! The recorded ends of turns (fixtures/turn-ends), with the registry entry read once a second as the host does.

use serde_json::{json, Value};

use super::registry::parse_entry;
use super::{Lookup, Notify, Status, Tracker};

const BASE: i64 = 1_798_538_400_000;

struct Moment {
    at: i64,
    status: Status,
    notify: Option<Notify>,
    error: Option<(String, bool)>,
}

fn steps(case: &str) -> Vec<Value> {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/turn-ends/claude.json");
    let all: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    all[case].as_array().unwrap().clone()
}

/// What the tracker told after each hook and read; the first read is `phase` ms into the first second.
fn play(steps: &[Value], phase: i64) -> Vec<Moment> {
    let mut tracker = Tracker::new(Lookup::Direct { home: "h".into() }, 7, 0.0, None);
    let end = steps.last().unwrap()["at"].as_i64().unwrap() + 2_000;
    let mut events: Vec<(i64, Option<&Value>)> = steps
        .iter()
        .filter(|step| step["hook"].is_object())
        .map(|step| (step["at"].as_i64().unwrap(), Some(&step["hook"])))
        .collect();
    events.extend(
        (0..)
            .map(|n| (BASE + phase + n * 1_000, None))
            .take_while(|(at, _)| *at <= end),
    );
    events.sort_by_key(|(at, _)| *at);
    let mut moments = Vec::new();
    for (at, hook) in events {
        let told = if let Some(hook) = hook {
            let event = hook["hook_event_name"].as_str().unwrap();
            tracker.hook_with(event, hook, at as f64, false, |_| false)
        } else {
            let written = steps
                .iter()
                .rfind(|step| step["status"].is_string() && step["at"].as_i64().unwrap() <= at);
            let entry = written.and_then(|step| {
                parse_entry(&json!({ "pid": 7, "sessionId": "s", "status": step["status"],
                    "statusUpdatedAt": step["statusUpdatedAt"] }))
            });
            tracker.registry(entry, None)
        };
        let error = tracker.update(None).error.map(|error| (error.text, error.sign_in));
        moments.push(Moment {
            at: at - BASE,
            status: tracker.status(),
            notify: told.and_then(|update| update.notify),
            error,
        });
    }
    moments
}

fn at_every_phase(steps: &[Value], check: impl Fn(&[Moment], i64)) {
    for phase in (0..1_000).step_by(10) {
        check(&play(steps, phase), phase);
    }
}

// #951
#[test]
fn a_queued_message_keeps_the_thread_busy_after_the_turn_it_waited_for() {
    at_every_phase(&steps("queued"), |moments, phase| {
        for moment in moments.iter().filter(|m| (12_695..15_726).contains(&m.at)) {
            assert_eq!(moment.status, Status::Busy, "{} at phase {phase}", moment.at);
        }
        assert_eq!(moments.last().unwrap().status, Status::Idle, "phase {phase}");
    });
}

// #973: the window's test counts the notices by the same file.
#[test]
fn what_is_told_of_a_queued_message_is_what_the_window_is_tested_with() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/turn-ends/told.json");
    let expected: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    for case in ["queued", "queuedBehindError"] {
        let mut before = Status::Starting;
        let mut told = Vec::new();
        for moment in play(&steps(case), 0) {
            if moment.status != before || moment.notify.is_some() {
                let mut step = json!({ "at": moment.at, "status": moment.status.as_str() });
                if let Some(notify) = moment.notify {
                    step["notify"] = json!(notify.as_str());
                }
                told.push(step);
            }
            before = moment.status;
        }
        assert_eq!(json!(told), expected[case], "{case}");
    }
    at_every_phase(&steps("queued"), |moments, phase| {
        let done = moments.iter().filter(|m| m.notify == Some(Notify::Done)).count();
        assert_eq!(done, 2, "each stop is told, phase {phase}");
    });
}

// #949
#[test]
fn a_turn_that_ends_in_an_error_leaves_the_thread_idle_with_it() {
    for (case, said, sign_in) in [
        ("signInLost", "Not authenticated", true),
        ("serverError", "500 Internal server error", false),
        ("limit", "usage limit has been reached", false),
    ] {
        let all = steps(case);
        at_every_phase(&all, |moments, phase| {
            let last = moments.last().unwrap();
            assert_eq!(last.status, Status::Idle, "{case}, phase {phase}");
            let (text, needs_sign_in) = last.error.as_ref().unwrap();
            assert!(text.contains(said), "{text}");
            assert_eq!(*needs_sign_in, sign_in, "{case}");
        });
        // A client from before the hook was asked for: at least its entry is followed.
        let without: Vec<Value> = all
            .into_iter()
            .filter(|step| step["hook"]["hook_event_name"] != "StopFailure")
            .collect();
        at_every_phase(&without, |moments, phase| {
            assert_eq!(moments.last().unwrap().status, Status::Idle, "{case}, phase {phase}");
        });
    }
}

#[test]
fn an_error_after_which_the_client_goes_on_is_none() {
    at_every_phase(&steps("retried"), |moments, phase| {
        let turn = moments.iter().filter(|m| (5_620..7_317).contains(&m.at));
        assert!(turn.clone().count() > 0);
        turn.for_each(|m| assert_eq!(m.status, Status::Busy, "{} at phase {phase}", m.at));
        assert!(moments.iter().all(|m| m.error.is_none()));
    });
    at_every_phase(&steps("queuedBehindError"), |moments, phase| {
        for moment in moments.iter().filter(|m| (10_673..12_703).contains(&m.at)) {
            assert_eq!(moment.status, Status::Busy, "{} at phase {phase}", moment.at);
            assert_eq!(moment.error, None);
        }
        let last = moments.last().unwrap();
        assert_eq!((last.status, &last.error), (Status::Idle, &None), "phase {phase}");
    });
    at_every_phase(&steps("helperFails"), |moments, phase| {
        assert!(moments.iter().all(|m| m.error.is_none()), "phase {phase}");
        let after = moments.iter().find(|m| m.at == 5_839).unwrap();
        assert_eq!(after.status, Status::Busy, "the turn goes on, phase {phase}");
    });
}

#[test]
fn an_interrupted_turn_ends_without_a_hook() {
    at_every_phase(&steps("interrupted"), |moments, phase| {
        assert_eq!(moments.last().unwrap().status, Status::Idle, "phase {phase}");
    });
}

#[test]
fn a_tool_call_of_its_own_shows_that_a_turn_goes_on() {
    let mut tracker = Tracker::new(Lookup::Direct { home: "h".into() }, 7, 0.0, None);
    let mut hook = |event: &str, payload: Value, at: f64| {
        tracker.hook_with(event, &payload, at, false, |_| false);
        tracker.status()
    };
    hook("UserPromptSubmit", json!({}), 1.0);
    assert_eq!(hook("Stop", json!({}), 2.0), Status::Idle);
    assert_eq!(hook("PreToolUse", json!({}), 1.5), Status::Idle, "came late");
    assert_eq!(hook("PreToolUse", json!({ "agent_id": "a1" }), 3.0), Status::Idle);
    assert_eq!(hook("PreToolUse", json!({}), 4.0), Status::Busy);
    // A question stands until it is answered.
    hook("Notification", json!({ "notification_type": "permission_prompt" }), 5.0);
    assert_eq!(hook("PreToolUse", json!({}), 6.0), Status::Waiting);
}

#[test]
fn a_gemini_turn_that_ended_in_an_error_has_it_until_the_next() {
    let lookup = Lookup::Agy {
        conversation_id: "c".into(),
    };
    let mut tracker = Tracker::new(lookup, 7, 0.0, None);
    tracker.hook("UserPromptSubmit", &json!({}));
    let ended = tracker
        .hook("Stop", &json!({ "error": "NOT_FOUND (code 404)" }))
        .unwrap();
    assert_eq!(ended.error.unwrap().text, "NOT_FOUND (code 404)");
    assert_eq!(tracker.hook("UserPromptSubmit", &json!({})).unwrap().error, None);
}
