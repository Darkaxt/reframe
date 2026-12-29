//! An auditor whose turn ended in an API error: no verdict comes until something is done, so a wait for one ends at once.

use serde_json::{json, Value};

use super::{field, SEATS};
use crate::quota;

/// The auditor of this request and the error it stands at, which the window writes in threads.json until its next turn.
/// An error from before the request is not of this audit.
pub(super) fn auditor<'a>(threads: &'a [Value], request: &Value, verdict: Option<&Value>) -> Option<&'a Value> {
    let known = verdict
        .map(|v| field(v, "auditor"))
        .unwrap_or(field(request, "auditorId"));
    let is_auditor = |thread: &&Value| match field(request, "decision") {
        _ if !known.is_empty() => field(thread, "id") == known,
        // Its thread had no id yet when it was asked for.
        "launch" => {
            field(thread, "name") == field(request, "auditor")
                && field(thread, "provider") == field(request, "provider")
                && field(thread, "openedBy") == field(request, "manager")
        }
        _ => false,
    };
    let thread = threads.iter().find(is_auditor)?;
    let at = thread["turnError"]["at"].as_i64()?;
    (at > request["at"].as_i64().unwrap_or(0)).then_some(thread)
}

/// The seat that takes the next audit when the last one's auditor stands at an error: the other, if it can.
pub(super) fn other_seat(
    threads: &[Value],
    last: Option<&(Value, Option<Value>)>,
    statuses: &[quota::SeatStatus],
) -> Option<usize> {
    let (request, verdict) = last?;
    // Also when the other seat answered in its place: the one asked still stands at its error.
    let failed = auditor(threads, request, verdict.as_ref()).or_else(|| auditor(threads, request, None))?;
    (0..SEATS.len()).find(|&i| SEATS[i].provider != field(failed, "provider") && statuses[i].eligible)
}

/// What the waiting manager is told.
pub(super) fn note(auditor: &Value, reading: Result<Value, String>, now: f64) -> String {
    let error = &auditor["turnError"];
    let (name, provider) = (field(auditor, "name"), field(auditor, "provider"));
    let next = if error["signIn"] == true {
        let whose = if provider == "openai" { "ChatGPT" } else { "Claude" };
        format!("Its sign-in is lost: the owner has to sign in to {whose} before it can go on.")
    } else {
        format!("Tell \"{name}\" to go on with message_thread, in the same audit.")
    };
    let others = SEATS.iter().filter(|seat| seat.provider != provider);
    let others: Vec<String> = others
        .map(|seat| match &reading {
            Err(why) => format!(
                "Whether the other seat, {}, can take it is not known ({why}).",
                seat.label
            ),
            Ok(reading) => {
                let found = quota::find_provider(quota::providers(reading), seat.quota);
                let status = quota::seat_status(found, seat.quota, now);
                if status.eligible {
                    let left = quota::format_left(status.weekly.unwrap_or(0.0));
                    format!(
                        "The other seat, {}, can take the audit ({left} weekly left): request_audit with the brief again \
                         gives it to that one.",
                        seat.label
                    )
                } else {
                    format!("The other seat, {}, cannot take it now ({}).", seat.label, status.note)
                }
            }
        })
        .collect();
    format!(
        "No verdict: the auditor \"{name}\" stopped on an error: \"{}\". {next} {} \
         A verdict for this request still counts, from either seat.",
        field(error, "text"),
        others.join(" ")
    )
}

/// The error as the answer has it.
pub(super) fn told(auditor: &Value) -> Value {
    json!({ "auditor": field(auditor, "name"), "error": auditor["turnError"]["text"], "at": auditor["turnError"]["at"] })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{append, status, SEATS};
    use super::*;

    struct Folder(std::path::PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn quota_of(codex: f64, claude: f64) -> Value {
        let provider = |id: &str, left: f64| {
            json!({ "id": id, "windows": [{ "status": "current", "windowMinutes": 10_080, "remainingPercent": left,
                "resetsAt": 9_000_000_000_i64 }] })
        };
        json!({ "providers": [provider("codex", codex), provider("claude", claude)] })
    }

    /// Waits for the verdict of a request made at 1000; an hour is never spent when the wait ends at once.
    fn wait(folder: &Folder, error: Value, signed_out: Value, claude: f64) -> Value {
        let auditor = json!({ "id": "a1", "name": "Reframe Auditor", "provider": "openai", "openedBy": "m1", "status": "idle",
            "turnError": error });
        let list = json!({ "signedOut": signed_out, "threads": [{ "id": "m1", "name": "Reframe", "openedBy": null }, auditor] });
        std::fs::write(folder.0.join("threads.json"), list.to_string()).unwrap();
        let limit = if error.is_null() {
            Duration::ZERO
        } else {
            Duration::from_secs(3_600)
        };
        let mut quota = || Ok(quota_of(80.0, claude));
        let (answer, receipt) = status(&folder.0, "Reframe", "m1", Some(limit), &|| false, &mut quota, 5_000);
        assert_eq!(receipt, None, "no verdict was given");
        serde_json::from_str(&answer).unwrap()
    }

    fn folder(name: &str) -> Folder {
        let folder = Folder(std::env::temp_dir().join(format!("reframe-audit-{name}-{}", std::process::id())));
        std::fs::create_dir_all(&folder.0).unwrap();
        folder
    }

    // #949
    #[test]
    fn a_wait_ends_at_once_with_the_auditors_error_and_names_the_other_seat() {
        let folder = folder("failed");
        for (decision, id) in [("launch", ""), ("wake", "a1")] {
            let request = json!({ "kind": "request", "id": "reframe-1000", "at": 1_000, "manager": "m1", "project": "Reframe",
                "decision": decision, "auditor": "Reframe Auditor", "auditorId": id, "provider": "openai" });
            append(&folder.0, &request).unwrap();
            let lost = json!({ "text": "API Error: Not authenticated", "signIn": true, "at": 2_000 });
            let told = wait(&folder, lost.clone(), json!(["openai"]), 60.0);
            let note = told["note"].as_str().unwrap();
            assert!(note.contains("API Error: Not authenticated"), "{note}");
            assert!(note.contains("the owner has to sign in to ChatGPT"), "{note}");
            assert!(note.contains("Fable, can take the audit (60% weekly left)"), "{note}");
            assert_eq!(told["auditorError"]["auditor"], "Reframe Auditor");
            let low = wait(&folder, lost, json!(["openai"]), 5.0);
            assert!(low["note"]
                .as_str()
                .unwrap()
                .contains("cannot take it now (below the floor)"));
            let server = json!({ "text": "API Error: 500", "signIn": false, "at": 2_000 });
            let told = wait(&folder, server, json!([]), 60.0);
            assert!(told["note"]
                .as_str()
                .unwrap()
                .contains("Tell \"Reframe Auditor\" to go on"));
            // Without one, or with one from before this request: it still runs.
            assert!(wait(&folder, Value::Null, json!([]), 60.0)["auditorError"].is_null());
        }
        let threads = [json!({ "id": "a1", "turnError": { "text": "x", "at": 900 } })];
        let request = json!({ "decision": "wake", "auditorId": "a1", "at": 1_000 });
        assert!(auditor(&threads, &request, None).is_none());
    }

    #[test]
    fn the_next_audit_goes_to_the_other_seat_while_the_auditor_stands_at_an_error() {
        let last = (
            json!({ "decision": "wake", "auditorId": "a1", "at": 1_000 }),
            None::<Value>,
        );
        let threads = [json!({ "id": "a1", "provider": "openai", "turnError": { "text": "x", "at": 2_000 } })];
        let seats = |reading: &Value| -> Vec<quota::SeatStatus> {
            let of = |seat: &super::super::Seat| {
                quota::seat_status(
                    quota::find_provider(quota::providers(reading), seat.quota),
                    seat.quota,
                    5.0,
                )
            };
            SEATS.iter().map(of).collect()
        };
        let both = seats(&quota_of(80.0, 60.0));
        assert_eq!(quota::choose_seat(&both), Some(0));
        assert_eq!(other_seat(&threads, Some(&last), &both), Some(1));
        // The other seat's auditor did the audit meanwhile: the failed one is still left out.
        let answered = (last.0.clone(), Some(json!({ "auditor": "a2", "verdict": "AUTHORIZE" })));
        assert_eq!(other_seat(&threads, Some(&answered), &both), Some(1));
        // The other cannot: the same one is asked again.
        assert_eq!(other_seat(&threads, Some(&last), &seats(&quota_of(80.0, 5.0))), None);
        assert_eq!(other_seat(&[json!({ "id": "a1" })], Some(&last), &both), None);
        // A lost sign-in leaves the seat out also without an auditor on it.
        let folder = folder("signed-out");
        std::fs::write(
            folder.0.join("threads.json"),
            r#"{"signedOut":["openai"],"threads":[]}"#,
        )
        .unwrap();
        let out = seats(&crate::sign_in::marked(&folder.0, quota_of(80.0, 60.0)));
        assert_eq!(quota::choose_seat(&out), Some(1));
        assert_eq!(out[0].note, "signed out: the owner has to sign in");
        assert_eq!(out[0].eligible_at, None);
    }
}
