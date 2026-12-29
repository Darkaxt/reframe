use super::*;

fn temp() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("reframe-audit-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("tasks")).unwrap();
    dir
}

fn unread() -> Result<Value, String> {
    Err("not read here".into())
}

fn window(minutes: f64, remaining: f64, resets: f64) -> Value {
    json!({ "status": "current", "windowMinutes": minutes, "remainingPercent": remaining, "resetsAt": resets })
}

fn quota(codex: (f64, f64), claude: (f64, f64)) -> Value {
    // Weekly resets are > 32 hours after test `now` so auditor floors apply unless a test sets a nearer reset.
    json!({ "ok": true, "quota": { "providers": [
        { "id": "codex", "state": "available", "windows": [window(300.0, codex.0, 2000.0), window(10080.0, codex.1, 200_000.0)] },
        { "id": "claude", "state": "available", "windows": [window(300.0, claude.0, 3000.0), window(10080.0, claude.1, 190_000.0)] },
    ] } })
}

#[test]
fn seats_follow_the_floors() {
    let far = 200_000.0;
    let q = quota((50.0, 75.0), (50.0, 56.0));
    let codex = quota::seat_status(q["quota"]["providers"].get(0), "codex", 100.0);
    assert!(codex.eligible);
    assert_eq!(codex.weekly, Some(75.0));
    let low = quota::seat_status(
        Some(&json!({ "state": "available", "windows": [window(300.0, 5.0, 2000.0), window(10080.0, 20.0, far)] })),
        "codex",
        100.0,
    );
    assert_eq!((low.eligible, low.eligible_at), (false, Some(far)));
    // Reset credits keep a seat under the floors eligible; none (or null) does not.
    let credited = quota::seat_status(
        Some(&json!({ "state": "available", "resetCredits": 1,
            "windows": [window(300.0, 5.0, 2000.0), window(10080.0, 20.0, far)] })),
        "codex",
        100.0,
    );
    assert_eq!((credited.eligible, credited.weekly), (true, Some(20.0)));
    assert!(credited.note.contains("1 reset credit held"));
    let spent = quota::seat_status(
        Some(&json!({ "state": "available", "resetCredits": 0,
            "windows": [window(300.0, 50.0, 2000.0), window(10080.0, 20.0, far)] })),
        "codex",
        100.0,
    );
    assert!(!spent.eligible);
    // Within 32 hours of a weekly reset, floors are lifted (a few percent is eligible); at 33 hours, floors apply.
    let now = 1_000.0;
    let at_31h = quota::seat_status(
        Some(&json!({ "state": "available",
            "windows": [window(300.0, 5.0, now + 1800.0), window(10080.0, 4.0, now + 31.0 * 3600.0)] })),
        "codex",
        now,
    );
    assert!(at_31h.eligible && !at_31h.credited, "{at_31h:?}");
    let at_33h = quota::seat_status(
        Some(&json!({ "state": "available",
            "windows": [window(300.0, 50.0, now + 1800.0), window(10080.0, 4.0, now + 33.0 * 3600.0)] })),
        "codex",
        now,
    );
    assert!(!at_33h.eligible, "{at_33h:?}");
    // A used-up window always blocks, even within 32 hours of a reset; so does less than one percent, not one.
    let used_up_31h = quota::seat_status(
        Some(&json!({ "state": "available",
            "windows": [window(300.0, 0.0, now + 1800.0), window(10080.0, 4.0, now + 31.0 * 3600.0)] })),
        "codex",
        now,
    );
    assert!(!used_up_31h.eligible, "{used_up_31h:?}");
    let left_31h = |percent: f64| {
        let windows = json!({ "state": "available", "windows": [window(10080.0, percent, now + 31.0 * 3600.0)] });
        quota::seat_status(Some(&windows), "codex", now).eligible
    };
    assert_eq!((left_31h(1.0), left_31h(0.7)), (true, false));
    let monthly = quota::seat_status(
        Some(&json!({ "state": "available",
            "windows": [window(10080.0, 99.0, far), window(43200.0, 5.0, 990_000.0)] })),
        "codex",
        100.0,
    );
    assert_eq!((monthly.eligible, monthly.weekly), (true, Some(99.0)));
    // Only the main limit counts: a further Codex limit (another bucket) neither replaces nor blocks it.
    let mut other = window(10080.0, 1.0, far + 500.0);
    other["bucket"] = json!("codex_other");
    let mut main = window(10080.0, 70.0, far);
    main["bucket"] = json!("codex");
    let buckets = quota::seat_status(
        Some(&json!({ "id": "codex", "state": "available", "windows": [main, other] })),
        "codex",
        100.0,
    );
    assert_eq!((buckets.eligible, buckets.weekly), (true, Some(70.0)));
    // Astra (seat 0) wins over Fable (seat 1) even when Fable has more weekly left.
    let astra_ok = quota::seat_status(
        Some(&json!({ "state": "available", "windows": [window(10080.0, 35.0, far)] })),
        "codex",
        100.0,
    );
    let fable_high = quota::seat_status(
        Some(&json!({ "state": "available", "windows": [window(10080.0, 90.0, far)] })),
        "claude",
        100.0,
    );
    assert_eq!(quota::choose_seat(&[astra_ok, fable_high.clone()]), Some(0));
    // A seat above its floors wins over a credited one with more weekly left (its short window is spent).
    let short_spent = quota::seat_status(
        Some(&json!({ "state": "available", "resetCredits": 1,
            "windows": [window(300.0, 3.0, 2000.0), window(10080.0, 60.0, far)] })),
        "codex",
        100.0,
    );
    assert!(short_spent.credited);
    assert_eq!(quota::choose_seat(&[short_spent.clone(), fable_high]), Some(1));
    assert_eq!(quota::choose_seat(&[short_spent, low.clone()]), Some(0));
    assert!(!quota::seat_status(Some(&json!({ "state": "stale", "windows": [] })), "codex", 100.0).eligible);
    assert!(!quota::seat_status(None, "codex", 100.0).eligible);
    // A refusal is known without the weekly window, with its reset.
    let refused = json!({ "state": "unavailable", "windows": [], "refused": { "at": 90.0, "until": 7_300.0 } });
    let refused = quota::seat_status(Some(&refused), "codex", 100.0);
    assert_eq!((refused.eligible, refused.eligible_at), (false, Some(7_300.0)));
    assert_eq!(refused.note, "refused for its limit, resets in 2 h");
    assert_eq!(utc_stamp(1_797_382_800.0), "20261216T010000Z");
    assert_eq!(
        parse_verdict("VERDICT: AUTHORIZE at 183d359889923630976c3198aa5e4d9704ac1911 for reframe-1."),
        Some(Ok((
            "AUTHORIZE".into(),
            "183d359889923630976c3198aa5e4d9704ac1911".into(),
            "reframe-1".into()
        )))
    );
    assert!(matches!(parse_verdict("VERDICT: BLOCK at deadbeef"), Some(Err(_))));
    assert!(matches!(
        parse_verdict("VERDICT: AUTHORIZE for reframe-1"),
        Some(Err(_))
    ));
    assert_eq!(parse_verdict("Criteria: ..."), None);
}

#[test]
fn launches_wakes_defers_and_records_verdicts() {
    let dir = temp();
    let threads = |extra: Value| {
        let mut list = vec![json!({ "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null })];
        if let Value::Array(more) = extra {
            list.extend(more);
        }
        std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
    };
    threads(json!([{ "id": "w1", "name": "Worker", "provider": "openai", "openedBy": "m1" }]));
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Audit it.").unwrap();
    let manager = Tasks {
        dir: dir.join("tasks"),
        session_id: "m1".into(),
    };
    let args = json!({ "project": "Reframe", "head": "abc1234", "base": "0001111", "brief_file": brief.to_str().unwrap(),
            "request": "Port the lamp panel as it is now", "reference": "Lamp 1.2, D:/lamp, list in lamp.md" });
    let mut posts: Vec<Value> = Vec::new();
    let models = ["gpt-6.3-astra".to_string()];
    let healthy = || Ok(quota((50.0, 75.0), (50.0, 56.0)));

    // A worker is refused and told its manager.
    let worker = Tasks {
        dir: dir.join("tasks"),
        session_id: "w1".into(),
    };
    let refused = request(&worker, &args, Some(&models), &mut healthy.clone(), &mut |_| true, 1000).unwrap_err();
    assert!(refused.contains("\"Reframe\""), "{refused}");

    // Without the owner's request, or the original it is based on, nothing is sent.
    for missing in ["request", "reference"] {
        let mut without = args.clone();
        without.as_object_mut().unwrap().remove(missing);
        let mut none = |_: &[u8]| -> bool { panic!("sent without {missing}") };
        let refused = request(&manager, &without, Some(&models), &mut healthy.clone(), &mut none, 1000).unwrap_err();
        assert!(refused.starts_with(&format!("Give {missing}")), "{refused}");
    }

    // Launch on the seat with more weekly left.
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let out = request(&manager, &args, Some(&models), &mut healthy.clone(), &mut post, 1000).unwrap();
    assert!(out.starts_with("launch"), "{out}");
    assert_eq!(posts[0]["name"], "Reframe Auditor");
    assert_eq!(
        (
            posts[0]["provider"].as_str(),
            posts[0]["model"].as_str(),
            posts[0]["effort"].as_str()
        ),
        (Some("openai"), Some("gpt-6.3-astra"), Some("high"))
    );
    let prompt = posts[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("deployment.\n\nAudit it.") && prompt.contains("for reframe-1000"),
        "{prompt}"
    );
    assert!(
        prompt.contains("quotes it: Port the lamp panel as it is now\n")
            && prompt.contains("based on: Lamp 1.2, D:/lamp, list in lamp.md\n"),
        "{prompt}"
    );
    assert!(issues_text(&[
        json!({ "number": 7, "title": "T", "labels": [{ "name": "audit" }, { "name": "audit:deferred" }] })
    ])
    .ends_with("- #7 [deferred] T"));

    // The auditor answers: only a full verdict line from the thread opened for the request is recorded.
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "medium", "openedBy": "m1", "status": "ended" },
        { "id": "x1", "name": "Other", "provider": "claude", "openedBy": "m1" },
    ]));
    let auditor = Tasks {
        dir: dir.join("tasks"),
        session_id: "a1".into(),
    };
    let other = Tasks {
        dir: dir.join("tasks"),
        session_id: "x1".into(),
    };
    let sha = "183d359889923630976c3198aa5e4d9704ac1911";
    assert!(
        note_verdict(&other, "VERDICT: AUTHORIZE at abcdef0 for reframe-1000", 1500)
            .unwrap()
            .contains("recorded")
    );
    assert!(
        note_verdict(&auditor, &format!("VERDICT: AUTHORIZE at {sha}\nCriteria"), 1800)
            .unwrap()
            .contains("not recorded")
    );
    note_verdict(
        &auditor,
        &format!("VERDICT: AUTHORIZE at {sha} for reframe-1000\nCriteria: ..."),
        2000,
    );
    assert_eq!(note_verdict(&auditor, "Just a note", 2001), None);
    // The launched auditor, renamed since, is bound by its first verdict; a sibling cannot replace it.
    threads(json!([
        { "id": "a1", "name": "Renamed", "provider": "openai", "model": "gpt-6.3-astra", "effort": "medium", "openedBy": "m1", "status": "ended" },
        { "id": "x1", "name": "Reframe Auditor", "provider": "openai", "openedBy": "m1" },
    ]));
    note_verdict(&other, "VERDICT: BLOCK at abcdef0 for reframe-1000", 2100);
    let status: Value = serde_json::from_str(
        &request(
            &manager,
            &json!({ "project": "reframe", "status": true }),
            None,
            &mut || Err("unused".into()),
            &mut |_| true,
            2500,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status["verdict"]["verdict"], "AUTHORIZE");
    assert_eq!(status["verdict"]["auditor"], "a1");
    assert_eq!(status["lastAuthorized"], sha);
    // The whole report comes with it, once as new; a wait then has nothing newer and ends at its limit (or a cancel).
    assert_eq!(status["new"], true);
    assert!(
        status["report"].as_str().unwrap().ends_with("Criteria: ..."),
        "{status}"
    );
    let again: Value = serde_json::from_str(
        &super::status(
            &dir,
            "Reframe",
            "m1",
            true,
            std::time::Duration::ZERO,
            &|| false,
            &mut unread,
            2600,
        )
        .0,
    )
    .unwrap();
    assert_eq!(again["new"], false);
    assert!(again["note"].as_str().unwrap().contains("still runs"), "{again}");
    assert!(again["report"].is_string());
    note_verdict(&auditor, "VERDICT: BLOCK at abcdef0 for reframe-1000\nA1 blocker", 2700);
    let (text, receipt) =
        wait_status(&manager, &json!({ "project": "Reframe" }), &|| false, &mut unread, 2800).unwrap();
    let next: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        (next["new"].as_bool(), next["verdict"]["verdict"].as_str()),
        (Some(true), Some("BLOCK"))
    );
    assert!(next["report"].as_str().unwrap().ends_with("A1 blocker"));
    // Not read until the caller wrote the answer and its receipt: a cancelled wait leaves it new.
    let (text, _) = wait_status(&manager, &json!({ "project": "Reframe" }), &|| true, &mut unread, 2850).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["new"], true);
    mark_read(&manager, &receipt.unwrap()).unwrap();
    let (text, receipt) = wait_status(&manager, &json!({ "project": "Reframe" }), &|| true, &mut unread, 2860).unwrap();
    assert_eq!(
        (serde_json::from_str::<Value>(&text).unwrap()["new"].as_bool(), receipt),
        (Some(false), None)
    );
    // The follow-up round authorizes again (the base below comes from it).
    note_verdict(&auditor, &format!("VERDICT: AUTHORIZE at {sha} for reframe-1000"), 2900);
    assert!(waits(
        &json!({ "method": "tools/call", "params": { "name": "request_audit",
        "arguments": { "project": "x", "status": true, "wait": true } } })
    ));

    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.2-sol", "effort": "medium", "openedBy": "m1", "status": "ended" },
    ]));
    // An auditor on another model (ended here) gets only the change, by id; once it is set, the brief, by id, with the base
    // from the ledger.
    posts.clear();
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let next = json!({ "project": "Reframe", "head": "def5678", "brief_file": brief.to_str().unwrap(),
        "request": "own fix: a crash", "reference": "None." });
    let out = request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 3000).unwrap();
    assert!(out.starts_with("model"), "{out}");
    assert_eq!((posts.len(), &posts[0]["setModel"]), (1, &json!("a1")));
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "high", "openedBy": "m1", "status": "ended" },
    ]));
    posts.clear();
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let out = request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 3100).unwrap();
    assert!(out.starts_with("wake"), "{out}");
    assert_eq!((posts.len(), &posts[0]["wake"]), (1, &json!("a1")));
    let ledger = ledger_entries(&dir);
    assert_eq!(ledger.last().unwrap()["base"], sha);
    assert_eq!(ledger.last().unwrap()["auditorId"], "a1");

    // A running auditor on another effort only: the change and the brief together (no loop when the record lags).
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": null, "openedBy": "m1", "status": "busy" },
    ]));
    posts.clear();
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let out = request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 3500).unwrap();
    assert!(out.starts_with("wake") && out.contains("effort default"), "{out}");
    assert!(out.contains("may start this audit at its previous effort"), "{out}");
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0]["setModel"], "a1");
    assert_eq!(posts[1]["wake"], "a1");

    // An auditor the owner opened (no opener) on another model: nothing sent, nothing recorded, nothing changed.
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.2-sol", "effort": "high", "openedBy": null, "status": "idle" },
    ]));
    let entries = ledger_entries(&dir).len();
    posts.clear();
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let out = request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 3600).unwrap();
    assert!(out.starts_with("model") && out.contains("No audit was sent"), "{out}");
    assert!(posts.is_empty());
    assert_eq!(ledger_entries(&dir).len(), entries);
    // On the seat's model at another effort: not changed, the brief at once.
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "medium", "openedBy": null, "status": "idle" },
    ]));
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    let out = request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 3650).unwrap();
    assert!(out.starts_with("wake") && out.contains("The owner opened it"), "{out}");
    assert_eq!((posts.len(), &posts[0]["wake"]), (1, &json!("a1")));

    // A chat named after its folder ("Reframe Auditor" is its folder's leaf) is no auditor: one is opened instead.
    threads(json!([
        { "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "high", "openedBy": null, "named": false, "status": "ended" },
    ]));
    let out = request(
        &manager,
        &next,
        Some(&models),
        &mut healthy.clone(),
        &mut |_| true,
        3700,
    )
    .unwrap();
    assert!(out.starts_with("launch"), "{out}");

    // A quota read that fails: an error, nothing sent, scheduled or recorded (not a deferral).
    let entries = ledger_entries(&dir).len();
    let mut sent = 0;
    let failed = request(
        &manager,
        &next,
        Some(&models),
        &mut || Err("timed out".into()),
        &mut |_| {
            sent += 1;
            true
        },
        3800,
    );
    assert!(
        failed
            .as_ref()
            .is_err_and(|e| e.contains("could not be read (timed out)")),
        "{failed:?}"
    );
    assert_eq!((sent, ledger_entries(&dir).len()), (0, entries));

    // No eligible seat: scheduled once at the earliest reset, then pending (recorded too).
    let low = || Ok(quota((50.0, 20.0), (50.0, 10.0)));
    let out = request(&manager, &next, Some(&models), &mut low.clone(), &mut |_| true, 4000).unwrap();
    assert!(out.starts_with("defer"), "{out}");
    let mut second = next.clone();
    second["head"] = json!("fed9999");
    second["request"] = json!("Bring the lamp panel over");
    second["reference"] = json!("Lamp 1.2, list in lamp.md");
    let out = request(&manager, &second, Some(&models), &mut low.clone(), &mut |_| true, 5000).unwrap();
    assert!(out.starts_with("pending"), "{out}");
    assert_eq!(ledger_entries(&dir).last().unwrap()["decision"], "pending");
    // The audit that runs at last is told of both, each with its own original; after its AUTHORIZE they are settled.
    let past = history(&ledger_entries(&dir), "Reframe", "m1");
    let told = waiting(&past);
    assert!(
        told.contains("- at def5678: own fix: a crash\n  Original: None.")
            && told.contains("- at fed9999: Bring the lamp panel over\n  Original: Lamp 1.2, list in lamp.md"),
        "{told}"
    );
    posts.clear();
    let mut post = |b: &[u8]| {
        posts.push(serde_json::from_slice(b).unwrap());
        true
    };
    request(&manager, &next, Some(&models), &mut healthy.clone(), &mut post, 6000).unwrap();
    // Its own original is none, a deferred one's is not: the rules for both are there, once.
    let brief = posts[0]["prompt"].as_str().unwrap();
    for part in [
        "quotes it: own fix: a crash\nOriginal it is based on: None.\n",
        "- at fed9999: Bring the lamp panel over\n  Original: Lamp 1.2, list in lamp.md",
        "- Where the original is \"none\":",
        "- Where there is an original: open it yourself",
        "all call it partial",
    ] {
        assert_eq!(brief.matches(part).count(), 1, "{part}: {brief}");
    }
    let mut settled = past;
    settled.push((
        json!({ "at": 6000, "decision": "wake" }),
        Some(json!({ "verdict": "AUTHORIZE" })),
    ));
    assert_eq!(waiting(&settled), "");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_thread_moved_to_the_top_level_is_a_manager_and_no_longer_an_auditor() {
    let dir = temp();
    let threads = |parent: Option<Value>| {
        let mut moved = json!({ "id": "a1", "name": "Rom Auditor", "provider": "openai", "model": "gpt-6.3-astra",
            "effort": "high", "openedBy": "m1" });
        if let Some(parent) = parent {
            moved["parent"] = parent;
        }
        let list = json!([
            { "id": "m1", "name": "Rom", "provider": "claude", "openedBy": null, "parent": null },
            { "id": "m2", "name": "Other", "provider": "claude", "openedBy": null, "parent": null },
            moved,
            { "id": "w1", "name": "Worker", "provider": "claude", "openedBy": "m1", "parent": "a1" },
        ]);
        std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
    };
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Audit it.").unwrap();
    let ask = |id: &str, args: &Value| {
        let me = Tasks {
            dir: dir.join("tasks"),
            session_id: id.into(),
        };
        let mut healthy = || Ok(quota((50.0, 75.0), (50.0, 56.0)));
        request(&me, args, None, &mut healthy, &mut |_| true, 1000)
    };
    let status = json!({ "project": "Rom", "status": true });
    let audit = json!({ "project": "Rom", "head": "abc1234", "base": "0001111", "brief_file": brief.to_str().unwrap(),
            "request": "own fix", "reference": "none" });

    // Listed under its opener, or in a list that does not say where: refused, and it is Rom's auditor.
    for parent in [None, Some(json!("m1"))] {
        threads(parent);
        assert!(ask("a1", &status).unwrap_err().contains("\"Rom\""));
        assert!(ask("m1", &audit).unwrap().starts_with("wake"));
    }
    // One the user opened and moved under another is that one's now: no audits of its own.
    let list = json!([
        { "id": "m1", "name": "Rom", "provider": "claude", "openedBy": null, "parent": null },
        { "id": "a1", "name": "Index", "provider": "claude", "openedBy": null, "parent": "m1" },
    ]);
    std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
    assert!(ask("a1", &status).unwrap_err().contains("\"Rom\""));
    // Under another manager: that one is named, and Rom gets a new auditor.
    threads(Some(json!("m2")));
    assert!(ask("a1", &status).unwrap_err().contains("\"Other\""));
    assert!(ask("m1", &audit).unwrap().starts_with("launch"));
    // At the top level: it runs its own audits, is the manager of the threads under it, and audits neither Rom nor itself.
    threads(Some(Value::Null));
    assert!(ask("a1", &status).is_ok());
    assert!(ask("w1", &status).unwrap_err().contains("\"Rom Auditor\""));
    assert!(ask("a1", &audit).unwrap().starts_with("launch"));
    assert!(ask("m1", &audit).unwrap().starts_with("launch"));
}

#[test]
fn a_brief_names_the_auditors_skill_and_repeats_its_rules_only_without_it() {
    let file = Path::new("C:\\home\\skills\\auditor-role\\SKILL.md");
    let named = intent("Make it so.", "none", "", Some(file));
    assert!(named.contains("C:/home/skills/auditor-role/SKILL.md") && named.contains("Make it so."));
    assert!(!named.contains("is a blocker"));
    let whole = intent("Make it so.", "none", "", None);
    assert!(whole.contains("is a blocker") && whole.contains("Make it so."));
}

// #867
#[test]
fn the_brief_of_every_audit_tells_who_committed_what() {
    let dir = temp();
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["commit", "-q", "--allow-empty", "-m", "work"]);
    let head = git(&["rev-parse", "HEAD"]);
    // The thread that made it is gone from the list since.
    let now = crate::tasks::now_ms() / 1_000;
    let entry = json!({ "time": now, "commit": head, "operation": "commit", "lines": { "product": [12, 3] },
        "threads": [{ "thread": "w9", "name": "Gone", "role": "worker", "manager": "m1" }] });
    std::fs::write(dir.join("commits.jsonl"), format!("{entry}\n")).unwrap();
    let list = |more: Value| {
        let manager = json!({ "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null });
        std::fs::write(dir.join("threads.json"), json!([manager, more]).to_string()).unwrap();
    };
    list(json!({ "id": "x", "name": "Other", "provider": "claude", "openedBy": "m1" }));
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Audit it.").unwrap();
    let manager = Tasks {
        dir: dir.join("tasks"),
        session_id: "m1".into(),
    };
    let args = json!({ "project": "Reframe", "head": head, "base": base, "brief_file": brief, "repo_dir": repo,
        "request": "own fix", "reference": "None." });
    let models = ["gpt-6.3-astra".to_string()];
    let mut posts: Vec<Value> = Vec::new();
    let mut ask = |left: f64, now: i64| {
        let mut post = |b: &[u8]| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        };
        let mut read = || Ok(quota((50.0, left), (50.0, 10.0)));
        request(&manager, &args, Some(&models), &mut read, &mut post, now).unwrap()
    };
    assert!(ask(20.0, 1_000).starts_with("defer"));
    assert!(ask(20.0, 2_000).starts_with("pending"));
    // The deferred audit runs: a launch; then one for the auditor that is there.
    assert!(ask(75.0, 3_000).starts_with("launch"));
    list(
        json!({ "id": "a1", "name": "Reframe Auditor", "provider": "openai", "model": "gpt-6.3-astra", "effort": "high",
        "openedBy": "m1", "status": "ended" }),
    );
    assert!(ask(75.0, 4_000).starts_with("wake"));
    let row = format!("| {} | Gone (worker) | commit | +12 -3 | 0 |", &head[..10]);
    for (key, post) in [("prompt", posts.len() - 2), ("message", posts.len() - 1)] {
        let text = posts[post][key].as_str().unwrap();
        assert!(text.contains(&row), "{text}");
        assert!(text.find("ize report").unwrap() < text.find("Who committed what").unwrap());
        assert!(text.contains("- Not known: 0 of 1 commits."), "{text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
