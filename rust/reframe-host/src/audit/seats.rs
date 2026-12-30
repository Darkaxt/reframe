//! A manager has two persistent auditors, one on each seat. A verdict for a request counts from either: when the one it
//! went to fails, the other may do the audit with the same request id.

use serde_json::Value;

use super::{field, find_auditor, name_key, SEATS};

/// The seat of the thread that gives a verdict, when it is the persistent auditor (`find_auditor`) of the manager and
/// project the request is from, or the very thread the request went to. Kept with the verdict: a thread renamed or moved
/// later stays what it was.
pub(super) fn of(threads: &[Value], entries: &[Value], request: &str, giver: &Value) -> Option<&'static str> {
    let request = entries
        .iter()
        .find(|e| e["kind"] == "request" && field(e, "id") == request)?;
    let seat = SEATS.iter().find(|seat| seat.provider == field(giver, "provider"))?;
    let (manager, id) = (field(request, "manager"), field(giver, "id"));
    let now = threads.iter().find(|t| field(t, "id") == manager);
    let names: Vec<&str> = [
        now.map_or("", |t| field(t, "name")),
        field(request, "managerName"),
        field(request, "project"),
    ]
    .into_iter()
    .filter(|name| !name.is_empty())
    .collect();
    let persistent = find_auditor(threads, seat.provider, &names, manager).is_some_and(|t| field(t, "id") == id);
    (persistent || field(request, "auditorId") == id).then_some(seat.label)
}

/// Whether this verdict on a launch comes from the auditor it opened: given on the request's own seat. A worker on the same
/// provider that passes a verdict on has no seat.
pub(super) fn is_launched(request: &Value, verdict: &Value) -> bool {
    if field(verdict, "auditorOpenedBy") != field(request, "manager")
        || field(verdict, "auditorProvider") != field(request, "provider")
    {
        return false;
    }
    match verdict.get("seat") {
        Some(given) => SEATS
            .iter()
            .any(|seat| seat.provider == field(request, "provider") && given == seat.label),
        // Recorded before the seat was kept: any thread this manager opened on that provider.
        None => true,
    }
}

/// Whether this verdict on the request comes from the manager's auditor on the seat it did not go to.
pub(super) fn is_other(request: &Value, verdict: &Value) -> bool {
    let provider = field(verdict, "auditorProvider");
    if provider == field(request, "provider") || !SEATS.iter().any(|seat| seat.provider == provider) {
        return false;
    }
    match verdict.get("seat") {
        Some(seat) => seat.is_string(),
        // Recorded before the seat was kept: by the name it had then, from a thread this manager opened.
        None => {
            let name = name_key(field(verdict, "auditorName"));
            field(verdict, "auditorOpenedBy") == field(request, "manager")
                && ["managerName", "project"]
                    .iter()
                    .map(|key| field(request, key))
                    .any(|of| !of.is_empty() && name == name_key(of) + "auditor")
        }
    }
}

/// What the manager is told of a verdict from the other seat; nothing for one from the auditor asked.
pub(super) fn note(request: &Value, verdict: &Value) -> String {
    if !is_other(request, verdict) {
        return String::new();
    }
    let seat = SEATS
        .iter()
        .find(|seat| seat.provider == field(verdict, "auditorProvider"));
    format!(
        " It comes from your auditor on the other seat ({}), not from the one the request went to.",
        seat.map_or("", |seat| seat.label)
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{append, ledger_entries, note_verdict, stage_verdict, status};
    use super::*;
    use crate::tasks::Tasks;
    use serde_json::json;

    const OLD: &str = "0001111";

    /// A profile where manager m1 has an auditor on each seat, and others stand near them.
    fn profile(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("reframe-seats-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        let thread = |id: &str, name: &str, provider: &str, parent: Value| json!({ "id": id, "name": name, "provider": provider, "openedBy": parent, "parent": parent, "status": "idle" });
        let mut failed = thread("a1", "Reframe Auditor", "openai", json!("m1"));
        failed["turnError"] = json!({ "text": "API Error: 500", "signIn": false, "at": 1_100 });
        let threads = json!([
            thread("m1", "Reframe", "claude", Value::Null),
            thread("m2", "Other", "claude", Value::Null),
            failed,
            thread("a2", "Reframe Auditor", "claude", json!("m1")),
            thread("w1", "Worker", "claude", json!("m1")),
            thread("w2", "Worker 2", "openai", json!("m1")),
            thread("g1", "Reframe Auditor", "gemini", json!("m1")),
            thread("b2", "Other Auditor", "claude", json!("m2")),
            thread("c2", "Reframe Auditor", "claude", json!("m2")),
        ]);
        std::fs::write(dir.join("threads.json"), json!({ "threads": threads }).to_string()).unwrap();
        dir
    }

    fn request(decision: &str) -> Value {
        json!({ "kind": "request", "id": "reframe-1000", "at": 1_000, "manager": "m1", "managerName": "Reframe",
            "project": "Reframe", "decision": decision, "auditor": "Reframe Auditor",
            "auditorId": if decision == "wake" { "a1" } else { "" }, "provider": "openai" })
    }

    fn says(dir: &std::path::Path, id: &str, verdict: &str, at: i64) {
        let thread = Tasks {
            dir: dir.join("tasks"),
            session_id: id.into(),
        };
        let told = note_verdict(
            &thread,
            &format!("VERDICT: {verdict} for reframe-1000\nReport of {id}"),
            at,
        );
        assert!(told.unwrap().starts_with(" Reframe recorded"));
    }

    fn ask(dir: &std::path::Path, limit: Duration) -> Value {
        let mut quota = || Err("not read here".to_owned());
        let (answer, _) = status(dir, "Reframe", "m1", Some(limit), &|| false, &mut quota, 5_000);
        serde_json::from_str(&answer).unwrap()
    }

    // #949, E7
    #[test]
    fn a_verdict_from_either_auditor_of_the_manager_counts_and_no_other() {
        for decision in ["wake", "launch"] {
            let dir = profile(decision);
            let before = json!({ "kind": "request", "id": "reframe-1", "at": 1, "manager": "m1", "project": "Reframe",
                "decision": "wake", "auditorId": "a1", "provider": "openai" });
            append(&dir, &before).unwrap();
            append(
                &dir,
                &json!({ "kind": "verdict", "at": 2, "request": "reframe-1", "verdict": "AUTHORIZE",
                "head": OLD, "auditor": "a1", "auditorProvider": "openai", "auditorOpenedBy": "m1" }),
            )
            .unwrap();
            append(&dir, &request(decision)).unwrap();
            for (at, id) in [
                (1_200, "w1"),
                (1_201, "g1"),
                (1_202, "b2"),
                (1_203, "c2"),
                (1_204, "m2"),
            ] {
                says(&dir, id, "AUTHORIZE at bad0bad", at);
            }
            let none = ask(&dir, Duration::ZERO);
            assert_eq!((&none["verdict"], &none["lastAuthorized"]), (&Value::Null, &json!(OLD)));

            says(&dir, "a2", "BLOCK at abcdef0", 1_300);
            let block = ask(&dir, Duration::from_secs(3_600));
            assert_eq!(
                (&block["new"], &block["verdict"]["verdict"]),
                (&json!(true), &json!("BLOCK"))
            );
            assert_eq!(block["lastAuthorized"], OLD);
            says(&dir, "a2", "AUTHORIZE at abcdef1", 1_400);
            let done = ask(&dir, Duration::from_secs(3_600));
            assert_eq!(done["verdict"]["auditor"], "a2");
            assert_eq!(done["verdict"]["seat"], SEATS[1].label);
            assert_eq!(done["lastAuthorized"], "abcdef1");
            assert!(done["report"].as_str().unwrap().ends_with("Report of a2"));
            assert!(done["note"].as_str().unwrap().contains(SEATS[1].label), "{done}");
            // The auditor asked comes back: its later verdict counts as before.
            says(&dir, "a1", "BLOCK at abcdef2", 1_500);
            let back = ask(&dir, Duration::from_secs(3_600));
            assert_eq!(back["verdict"]["seat"], SEATS[0].label);
            assert_eq!(back["lastAuthorized"], OLD);
            assert!(!back["note"].as_str().unwrap().contains("other seat"));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    // #966
    #[test]
    fn a_worker_that_passes_a_verdict_on_first_does_not_stand_for_the_launched_auditor() {
        for (provider, worker, auditor) in [("openai", "w2", "a1"), ("claude", "w1", "a2")] {
            let dir = profile(&format!("relayed-{provider}"));
            let checkout = std::path::Path::new("C:/work/reframe");
            let mut launch = request("launch");
            launch["provider"] = json!(provider);
            launch["checkout"] = json!("C:/work/reframe");
            append(&dir, &launch).unwrap();
            says(&dir, worker, "AUTHORIZE at bad0bad", 1_200);
            let relayed = ask(&dir, Duration::ZERO);
            assert!(
                relayed["verdict"].is_null() && relayed["lastAuthorized"].is_null(),
                "{relayed}"
            );
            assert_eq!(stage_verdict(&dir, checkout), None);

            says(&dir, auditor, "BLOCK at abcdef0", 1_300);
            let corrected = ask(&dir, Duration::ZERO);
            assert_eq!(corrected["verdict"]["auditor"], auditor);
            assert_eq!(corrected["verdict"]["verdict"], "BLOCK");
            assert!(corrected["lastAuthorized"].is_null(), "{corrected}");
            assert_eq!(stage_verdict(&dir, checkout).unwrap(), "BLOCK at abcdef0");

            says(&dir, auditor, "AUTHORIZE at abcdef1", 1_400);
            says(&dir, worker, "BLOCK at bad0bad", 1_500);
            assert_eq!(ask(&dir, Duration::ZERO)["lastAuthorized"], "abcdef1");
            assert_eq!(stage_verdict(&dir, checkout).unwrap(), "AUTHORIZE at abcdef1");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn a_launch_is_answered_from_its_own_seat_and_older_records_by_provider() {
        let launch = request("launch");
        let given = json!({ "auditorName": "Renamed", "auditorProvider": "openai", "auditorOpenedBy": "m1" });
        assert!(is_launched(&launch, &given), "recorded before the seat was kept");
        for (seat, counts) in [
            (json!(SEATS[0].label), true),
            (json!(SEATS[1].label), false),
            (Value::Null, false),
        ] {
            let mut verdict = given.clone();
            verdict["seat"] = seat;
            assert_eq!(is_launched(&launch, &verdict), counts, "{verdict}");
        }
        let mut stranger = given.clone();
        stranger["auditorOpenedBy"] = json!("m2");
        assert!(!is_launched(&launch, &stranger));
    }

    #[test]
    fn a_verdict_recorded_before_the_seat_was_kept_counts_by_its_name() {
        let given = |name: &str, provider: &str, opener: &str| json!({ "auditorName": name, "auditorProvider": provider, "auditorOpenedBy": opener });
        let request = request("wake");
        assert!(is_other(&request, &given("reframe auditor", "claude", "m1")));
        for (name, provider, opener) in [
            ("Worker", "claude", "m1"),
            ("Reframe Auditor", "claude", "m2"),
            ("Reframe Auditor", "gemini", "m1"),
            ("Reframe Auditor", "openai", "m1"),
        ] {
            assert!(!is_other(&request, &given(name, provider, opener)));
        }
    }

    #[test]
    fn a_verdict_for_an_unknown_request_has_no_seat() {
        let dir = profile("unknown");
        says(&dir, "a2", "AUTHORIZE at abcdef0", 1_200);
        assert!(ledger_entries(&dir)[0]["seat"].is_null());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
