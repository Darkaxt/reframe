use super::*;
use crate::testdir::TestDir;
use std::cell::Cell;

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

fn file(dir: &TestDir) -> PathBuf {
    dir.path().join("profile").join(FILE)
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
    // Old: stale, and no credit count beside it.
    let later = summary(&store, NOW + 600.0);
    let codex = find(&later, "codex");
    assert_eq!(codex["state"], "stale");
    assert!(codex["resetCredits"].is_null());
    assert_eq!(find(&later, "claude")["state"], "unavailable");
}

#[test]
fn codex_is_due_after_four_minutes_and_a_minute_after_a_failure_ends() {
    let mut store = load(Path::new("missing"));
    assert!(ingest_codex(&mut store, &json!({ "rateLimits": null }), NOW).is_err());
    assert!(ingest_codex(&mut store, &codex_answer(150.0, NOW + 60.0), NOW).is_err());
    ingest_codex(&mut store, &codex_answer(10.0, NOW + 3600.0), NOW).unwrap();
    assert!(!codex_due(&store, NOW + 60.0));
    assert!(codex_due(&store, NOW + CODEX_REREAD));
    codex_failed(&mut store, NOW + 300.0, "timed out");
    assert_eq!(find(&summary(&store, NOW + 301.0), "codex")["state"], "stale");
    assert!(!codex_due(&store, NOW + 310.0));
    assert!(codex_due(&store, NOW + 300.0 + RETRY_AFTER));
}

#[test]
fn a_failure_is_reported_until_a_read_works() {
    let dir = TestDir::new();
    let file = file(&dir);
    let answer = quota(&file, None, &|| NOW, || Err("not signed in".into()));
    assert_eq!(answer["codexError"], "not signed in");
    assert_eq!(find(&answer, "codex")["state"], "unavailable");
    assert!(require_codex(answer).is_err());
    // Within the minute it is not tried again, and still reported (request_audit sends and schedules nothing).
    let again = quota(&file, None, &|| NOW + 10.0, || panic!("read again"));
    assert_eq!(again["codexError"], "not signed in");
    assert_eq!(require_codex(again).unwrap_err(), "not signed in");
    let works = quota(&file, None, &|| NOW + 70.0, || Ok(codex_answer(5.0, NOW + 9000.0)));
    assert!(works.get("codexError").is_none());
    assert!(require_codex(works).is_ok());
    // A later read fails: the last weekly figure, not reset yet, still serves.
    let stale = quota(&file, None, &|| NOW + 7200.0, || Err("offline".into()));
    assert_eq!(stale["codexError"], "offline");
    assert_ne!(find(&stale, "codex")["state"], "available");
    assert!(require_codex(stale).is_ok());
    let reset = quota(&file, None, &|| NOW + 9100.0, || Err("offline".into()));
    assert_eq!(require_codex(reset).unwrap_err(), "offline");
}

#[test]
fn a_read_is_dated_when_it_ends() {
    let dir = TestDir::new();
    let file = file(&dir);
    // The read starts at NOW and ends at NOW + 2; the window it reports reset at NOW + 1, during the read.
    let clock = Cell::new(NOW);
    let answer = quota(&file, None, &|| clock.get(), || {
        clock.set(NOW + 2.0);
        Ok(codex_answer(10.0, NOW + 1.0))
    });
    assert!(answer["codexError"].is_string());
    assert!(find(&answer, "codex")["windows"].as_array().unwrap().is_empty());
    // A slow failure (30 s) is retried a minute after it ended, not after it began.
    let clock = Cell::new(NOW + 100.0);
    quota(&file, None, &|| clock.get(), || {
        clock.set(NOW + 130.0);
        Err("slow".into())
    });
    assert!(!codex_due(&load(&file), NOW + 100.0 + RETRY_AFTER));
    assert!(codex_due(&load(&file), NOW + 130.0 + RETRY_AFTER));
}

#[test]
fn a_window_the_last_codex_read_omitted_stays_not_reported() {
    let mut store = load(Path::new("missing"));
    let mut both = codex_answer(10.0, NOW + 9000.0);
    both["rateLimitsByLimitId"]["codex"]["secondary"] =
        json!({ "usedPercent": 90, "windowDurationMins": 300, "resetsAt": NOW + 3000.0 });
    ingest_codex(&mut store, &both, NOW).unwrap();
    ingest_codex(&mut store, &codex_answer(11.0, NOW + 9000.0), NOW + 241.0).unwrap();
    for at in [NOW + 300.0, NOW + 542.0] {
        let codex = find(&summary(&store, at), "codex").clone();
        let five = codex["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["windowMinutes"] == 300)
            .unwrap()
            .clone();
        assert_eq!(five["status"], "not_reported", "{at}");
        assert_eq!(codex["limiting"], "weekly");
    }
}

#[test]
fn further_codex_limits_have_ids_of_their_own() {
    let mut store = load(Path::new("missing"));
    let mut answer = codex_answer(10.0, NOW + 9000.0);
    answer["rateLimitsByLimitId"]["codex_other"] =
        json!({ "primary": { "usedPercent": 99, "windowDurationMins": 10080, "resetsAt": NOW + 9000.0 } });
    ingest_codex(&mut store, &answer, NOW).unwrap();
    let ids: Vec<Value> = find(&summary(&store, NOW), "codex")["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].clone())
        .collect();
    assert_eq!(ids, [json!("weekly"), json!("codex_other-weekly")]);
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
        json!({ "schema": 1, "observed_at": NOW, "five_hour": null,
            "seven_day": { "used_percentage": 50.0, "resets_at": NOW + 1000.0 } })
        .to_string(),
    );
    dir.write(
        "inbox/antigravity-statusline.json",
        json!({ "schema": 1, "observed_at": NOW,
            "buckets": { "gemini-weekly": { "remaining_fraction": 0.25, "resets_at": NOW + 5000.0 }, "odd": {} } })
        .to_string(),
    );
    let inbox = dir.path().join("inbox");
    let file = file(&dir);
    let answer = quota(&file, Some(&inbox), &|| NOW + 60.0, || {
        Ok(codex_answer(5.0, NOW + 9000.0))
    });
    assert_eq!(find(&answer, "claude")["windows"][0]["remainingPercent"], 50.0);
    let agy = find(&answer, "antigravity");
    assert_eq!(agy["windows"][0]["id"], "gemini-weekly");
    assert_eq!(agy["windows"][0]["label"], "Gemini weekly");
    assert_eq!(agy["windows"][0]["usedPercent"], 75.0);
    assert_eq!(find(&answer, "codex")["state"], "available");
    assert!(answer.get("storeError").is_none());
    // Saved: the next ask within the re-read time does not read Codex again.
    let again = quota(&file, None, &|| NOW + 120.0, || panic!("read again"));
    assert_eq!(find(&again, "codex")["windows"][0]["remainingPercent"], 95.0);
    // No temporary files are left beside it (the lock sidecars stay).
    let mut names: Vec<String> = fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [FILE, "quota.json.lock", "quota.json.refresh"]);
}

#[test]
fn a_status_line_written_during_a_codex_read_is_kept() {
    let dir = TestDir::new();
    let file = file(&dir);
    let answer = quota(&file, None, &|| NOW, || {
        // The host writes a status line's quota while the Codex CLI is asked.
        let (_, saved) = update(&file, |store| {
            ingest_claude(
                store,
                &json!({ "seven_day": { "used_percentage": 20, "resets_at": NOW + 500.0 } }),
                NOW,
            )
        });
        saved.unwrap();
        Ok(codex_answer(5.0, NOW + 9000.0))
    });
    assert_eq!(find(&answer, "claude")["state"], "available");
    let saved = summary(&load(&file), NOW);
    assert_eq!(find(&saved, "claude")["state"], "available");
    assert_eq!(find(&saved, "codex")["state"], "available");
}

#[test]
fn a_caller_finding_a_read_running_takes_its_result() {
    let dir = TestDir::new();
    let file = file(&dir);
    let (held, started) = mpsc::channel();
    let other = {
        let file = file.clone();
        std::thread::spawn(move || {
            let reading = lock(file.with_extension("json.refresh"), LOCK_WAIT).unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            let (_, saved) = update(&file, |store| {
                ingest_codex(store, &codex_answer(7.0, NOW + 9000.0), NOW).unwrap();
                true
            });
            saved.unwrap();
            drop(reading);
        })
    };
    started.recv().unwrap();
    let answer = quota(&file, None, &|| NOW + 1.0, || panic!("read twice"));
    other.join().unwrap();
    assert_eq!(find(&answer, "codex")["windows"][0]["remainingPercent"], 93.0);
}

#[test]
fn a_lock_is_held_until_dropped_and_excludes_others() {
    let dir = TestDir::new();
    let path = dir.path().join("x.lock");
    let first = lock(path.clone(), LOCK_WAIT).unwrap();
    assert!(lock(path.clone(), Duration::from_millis(100))
        .unwrap_err()
        .contains("stayed locked"));
    drop(first);
    assert!(lock(path, Duration::from_millis(100)).is_ok());
}

#[test]
fn a_store_that_cannot_be_read_is_not_replaced() {
    let dir = TestDir::new();
    // A folder where the file should be: reading it fails other than NotFound.
    let file = dir.path().join("profile").join(FILE);
    fs::create_dir_all(&file).unwrap();
    let (store, saved) = update(&file, |store| {
        ingest_claude(
            store,
            &json!({ "seven_day": { "used_percentage": 20, "resets_at": NOW + 500.0 } }),
            NOW,
        )
    });
    assert!(saved.is_err());
    assert!(file.is_dir());
    assert_eq!(find(&summary(&store, NOW), "claude")["state"], "available");
    // The CLI is not asked while the store cannot be read (it says nothing of the last read or failure); for
    // request_audit, with no available Codex reading, the store error is an error.
    let answer = quota(&file, None, &|| NOW, || panic!("read without a store"));
    assert!(answer["storeError"].is_string());
    assert!(require_codex(answer).is_err());
    assert!(
        require_codex(json!({ "providers": [{ "id": "codex", "state": "unavailable" }], "storeError": "x" })).is_err()
    );
    assert!(
        require_codex(json!({ "providers": [{ "id": "codex", "state": "available" }], "storeError": "x" })).is_ok()
    );
}

#[test]
fn the_note_gives_each_provider_s_current_windows() {
    let mut store = load(Path::new("missing"));
    ingest_codex(&mut store, &codex_answer(31.0, NOW + 3.0 * 3600.0), NOW).unwrap();
    ingest_claude(
        &mut store,
        &json!({ "five_hour": { "used_percentage": 12.0, "resets_at": NOW + 600.0 },
                 "seven_day": { "used_percentage": 98.0, "resets_at": NOW + 7200.0 } }),
        NOW,
    );
    let (line, figures) = note(&summary(&store, NOW + 60.0)).unwrap();
    assert!(line.contains("Codex weekly 65%"), "{line}");
    assert!(line.contains("Claude 5-hour 85%, weekly 0%"), "{line}");
    assert!(line.contains("Antigravity not read lately"), "{line}");
    assert!(line.contains("rounded down to 5"), "{line}");
    assert_eq!(
        figures,
        "Codex weekly 65%; Claude 5-hour 85%, weekly 0%; Antigravity not read lately"
    );
    // Two hours on: the Claude windows have reset, Codex is stale and says how old its reading is; the figures leave
    // the age out.
    let (later, figures) = note(&summary(&store, NOW + 2.0 * 3600.0 + 60.0)).unwrap();
    assert!(later.contains("Codex weekly 65% (read 2 h ago)"), "{later}");
    assert!(later.contains("Claude not read lately"), "{later}");
    assert_eq!(
        figures,
        "Codex weekly 65%; Claude not read lately; Antigravity not read lately"
    );
    // Nothing current at all: no note.
    assert!(note(&summary(&load(Path::new("missing")), NOW)).is_none());
}

#[test]
fn history_records_changes_detects_resets_and_prunes_after_35_days() {
    let mut store = load(Path::new("missing"));
    let reset1 = NOW + 7.0 * 86_400.0;
    // Small increase (1.8 -> 2.2) is recorded so the peak is kept and a subsequent drop to 0 is detected as a reset (#882).
    ingest_codex(&mut store, &codex_answer(1.8, reset1), NOW).unwrap();
    ingest_codex(&mut store, &codex_answer(2.2, reset1), NOW + 30.0).unwrap();
    ingest_codex(&mut store, &codex_answer(0.0, reset1), NOW + 60.0).unwrap();
    let early = window_history(&store, "codex", "codex:10080");
    assert_eq!(early.len(), 3);
    assert_eq!(early[1].used, 2.2);
    assert!(is_reset(&early[1], &early[2]));
    // Small fall (idle thread repeating old reading) is neither recorded nor a reset.
    ingest_codex(&mut store, &codex_answer(40.0, reset1), NOW + 100.0).unwrap();
    ingest_codex(&mut store, &codex_answer(41.0, reset1), NOW + 110.0).unwrap();
    ingest_codex(&mut store, &codex_answer(40.0, reset1), NOW + 120.0).unwrap();
    ingest_codex(&mut store, &codex_answer(41.0, reset1), NOW + 130.0).unwrap();
    ingest_codex(&mut store, &codex_answer(42.0, reset1), NOW + 140.0).unwrap();
    // Earlier-window reading (reset >1h before known) is passed over by history.
    ingest_codex(&mut store, &codex_answer(50.0, reset1 - 7200.0), NOW + 150.0).unwrap();
    // Early reset (fell by >=2 points to less than half at same reset): recorded and detected as reset.
    ingest_codex(&mut store, &codex_answer(60.0, reset1), NOW + 160.0).unwrap();
    ingest_codex(&mut store, &codex_answer(0.0, reset1), NOW + 180.0).unwrap();
    // Rolling reset while unused (0%): not a reset.
    let rolling = QuotaSample {
        at: NOW + 200.0,
        used: 0.0,
        reset: reset1 + 7200.0,
    };
    assert!(!is_reset(
        &QuotaSample {
            at: NOW + 180.0,
            used: 0.0,
            reset: reset1,
        },
        &rolling
    ));
    // Scheduled reset after non-zero use (reset jumped > 1h): recorded and detected as reset.
    ingest_codex(&mut store, &codex_answer(5.0, reset1), NOW + 210.0).unwrap();
    let reset2 = reset1 + 7.0 * 86_400.0;
    ingest_codex(&mut store, &codex_answer(5.0, reset2), NOW + 240.0).unwrap();
    let hist = window_history(&store, "codex", "codex:10080");
    assert!(!hist.iter().any(|s| s.used == 50.0));
    let sixty = hist.iter().position(|s| s.used == 60.0).unwrap();
    assert!(is_reset(&hist[sixty], &hist[sixty + 1]));
    assert!(is_reset(&hist[sixty + 2], &hist[sixty + 3]));
    // Non-weekly (5-hour) windows are never recorded in history (keeps quota.json small).
    ingest_claude(
        &mut store,
        &json!({ "five_hour": { "used_percentage": 20.0, "resets_at": NOW + 3600.0 },
                 "seven_day": { "used_percentage": 15.0, "resets_at": reset1 } }),
        NOW + 250.0,
    );
    assert!(store["providers"]["claude"]["history"]["claude:300"].is_null());
    assert_eq!(
        store["providers"]["claude"]["history"]["claude:10080"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // 36 days later: older readings are pruned.
    let later = NOW + 36.0 * 86_400.0;
    ingest_codex(&mut store, &codex_answer(5.0, later + 86_400.0), later).unwrap();
    let pruned = window_history(&store, "codex", "codex:10080");
    assert_eq!(pruned.len(), 1);
    assert_eq!(pruned[0].used, 5.0);
}

#[test]
fn a_refusal_holds_until_its_time_against_readings_that_say_otherwise() {
    let reading = |used: f64, reset: f64| json!({ "five_hour": { "used_percentage": used, "resets_at": reset } });
    let refused = |store: &Value, now: f64| {
        let answer = summary(store, now);
        let claude = answer["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "claude");
        claude.unwrap().get("refused").cloned()
    };
    let mut store = json!({ "schema": 1, "providers": {} });
    ingest_claude(&mut store, &reading(99.3, 10_000.0), 100.0);
    assert_eq!(refused(&store, 150.0), None);
    assert!(refuse(&mut store, "claude", 200.0, Some(9_990.0), None));
    assert_eq!(refused(&store, 201.0), Some(json!({ "at": 200.0, "until": 9_990.0 })));
    // The same line read again, and a later refusal that names no time, change nothing.
    assert!(!refuse(&mut store, "claude", 200.0, Some(9_990.0), None));
    assert!(!refuse(&mut store, "claude", 300.0, None, None));
    ingest_claude(&mut store, &reading(50.0, 10_000.0), 400.0);
    assert!(refused(&store, 401.0).is_some(), "a reading of the same window");
    assert_eq!(refused(&store, 9_991.0), None, "its time has passed");
    ingest_claude(&mut store, &reading(1.0, 18_500.0), 500.0);
    assert_eq!(refused(&store, 501.0), None, "the window was renewed early");
    // Without a time: until the next reading.
    assert!(refuse(&mut store, "claude", 10_000.0, None, None));
    assert_eq!(
        refused(&store, 10_001.0),
        Some(json!({ "at": 10_000.0, "until": null }))
    );
    ingest_claude(&mut store, &reading(2.0, 18_500.0), 10_002.0);
    assert_eq!(refused(&store, 10_003.0), None);
}
