use super::*;
use crate::testdir::TestDir;

const NOW: f64 = 1_800_000_000.0;

fn codex_answer(used: f64, reset: f64) -> Value {
    json!({
        "rateLimits": { "limitId": "codex",
            "primary": { "usedPercent": used, "windowDurationMins": 10080, "resetsAt": reset } },
        "rateLimitsByLimitId": { "codex": { "limitId": "codex",
            "primary": { "usedPercent": used, "windowDurationMins": 10080, "resetsAt": reset },
            "secondary": null, "credits": { "balance": "40523.99" }, "planType": "prolite" } },
        "rateLimitResetCredits": { "availableCount": 2 },
    })
}

fn find<'a>(summary: &'a Value, id: &str) -> &'a Value {
    summary["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

#[test]
fn a_codex_read_gives_the_coordinator_shape() {
    let mut store = load(Path::new("missing"));
    ingest_codex(&mut store, &codex_answer(31.0, NOW + 3600.0), NOW).unwrap();
    let answer = summary(&store, NOW + 60.0);
    let codex = find(&answer, "codex");
    assert_eq!(codex["state"], "available");
    assert_eq!(codex["plan"], "prolite");
    assert_eq!(codex["resetCredits"], 2);
    let window = &codex["windows"][0];
    assert_eq!(window["id"], "weekly");
    assert_eq!(window["status"], "current");
    assert_eq!(window["remainingPercent"], 69.0);
    assert_eq!(window["resetsAt"], NOW + 3600.0);
    assert_eq!(window["windowMinutes"], 10080);
    assert_eq!(codex["limiting"], "weekly");
    // Old: stale, its windows no longer current, and no credit count beside it.
    let later = summary(&store, NOW + 600.0);
    let codex = find(&later, "codex");
    assert_eq!(codex["state"], "stale");
    assert!(codex["resetCredits"].is_null());
    assert_eq!(find(&later, "claude")["state"], "unavailable");
}

#[test]
fn an_invalid_codex_answer_is_an_error_and_a_failed_read_makes_it_stale() {
    let mut store = load(Path::new("missing"));
    assert!(ingest_codex(&mut store, &json!({ "rateLimits": null }), NOW).is_err());
    assert!(ingest_codex(&mut store, &codex_answer(150.0, NOW + 60.0), NOW).is_err());
    ingest_codex(&mut store, &codex_answer(10.0, NOW + 3600.0), NOW).unwrap();
    assert!(!codex_due(&store, NOW + 60.0));
    // Due again after four minutes; a failed read leaves it stale, tried again a minute later.
    assert!(codex_due(&store, NOW + CODEX_REREAD));
    codex_failed(&mut store, NOW + 300.0);
    assert_eq!(find(&summary(&store, NOW + 290.0), "codex")["state"], "stale");
    assert!(!codex_due(&store, NOW + 310.0));
    assert!(codex_due(&store, NOW + 300.0 + RETRY_AFTER));
}

#[test]
fn a_window_whose_reset_passed_is_not_reported() {
    let mut store = load(Path::new("missing"));
    assert!(ingest_claude(
        &mut store,
        &json!({ "five_hour": { "used_percentage": 40, "resets_at": NOW + 100.0 },
                 "seven_day": { "used_percentage": 91, "resets_at": (NOW + 86400.0) * 1000.0 } }),
        NOW
    ));
    let claude = find(&summary(&store, NOW + 200.0), "claude").clone();
    assert_eq!(claude["state"], "available");
    let windows = claude["windows"].as_array().unwrap();
    assert_eq!(windows[0]["id"], "five-hour");
    assert_eq!(windows[0]["status"], "not_reported");
    assert_eq!(windows[1]["status"], "current");
    assert_eq!(windows[1]["resetsAt"], NOW + 86400.0);
    // The same or an older reading changes nothing.
    assert!(!ingest_claude(
        &mut store,
        &json!({ "seven_day": { "used_percentage": 1, "resets_at": NOW + 9.0 } }),
        NOW
    ));
}

#[test]
fn the_coordinator_inboxes_are_read() {
    let dir = TestDir::new();
    dir.write(
        "inbox/claude-statusline.json",
        &json!({ "schema": 1, "observed_at": NOW, "five_hour": null,
            "seven_day": { "used_percentage": 50.0, "resets_at": NOW + 1000.0 } })
        .to_string(),
    );
    dir.write(
        "inbox/antigravity-statusline.json",
        &json!({ "schema": 1, "observed_at": NOW,
            "buckets": { "gemini-weekly": { "remaining_fraction": 0.25, "resets_at": NOW + 5000.0 }, "odd": {} } })
        .to_string(),
    );
    let inbox = PathBuf::from(dir.text("inbox"));
    let file = PathBuf::from(dir.text("profile")).join(FILE);
    let answer = quota(&file, Some(&inbox), NOW + 60.0, || Ok(codex_answer(5.0, NOW + 9000.0)));
    assert_eq!(find(&answer, "claude")["windows"][0]["remainingPercent"], 50.0);
    let agy = find(&answer, "antigravity");
    assert_eq!(agy["windows"][0]["id"], "gemini-weekly");
    assert_eq!(agy["windows"][0]["label"], "Gemini weekly");
    assert_eq!(agy["windows"][0]["usedPercent"], 75.0);
    assert_eq!(find(&answer, "codex")["state"], "available");
    // Saved: the next ask within the re-read time does not read Codex again.
    let again = quota(&file, None, NOW + 120.0, || panic!("read again"));
    assert_eq!(find(&again, "codex")["windows"][0]["remainingPercent"], 95.0);
}

#[test]
fn a_failed_read_is_reported_and_kept() {
    let dir = TestDir::new();
    let file = PathBuf::from(dir.text("profile")).join(FILE);
    let answer = quota(&file, None, NOW, || Err("not signed in".into()));
    assert_eq!(answer["codexError"], "not signed in");
    assert_eq!(find(&answer, "codex")["state"], "unavailable");
    // Not tried again within the minute.
    let again = quota(&file, None, NOW + 10.0, || panic!("read again"));
    assert!(again.get("codexError").is_none());
}
