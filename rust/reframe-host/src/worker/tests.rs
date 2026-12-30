use super::*;

fn temp(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("reframe-worker-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(dir.join("tasks")).unwrap();
    dir
}

fn win(bucket: &str, minutes: f64, remaining: f64, resets_at: f64) -> Value {
    json!({
        "status": "current",
        "bucket": bucket,
        "windowMinutes": minutes,
        "remainingPercent": remaining,
        "resetsAt": resets_at,
    })
}

fn make_quota(gemini: Option<Value>, claude: Option<Value>, codex: Option<Value>) -> Value {
    let mut providers = Vec::new();
    if let Some(g) = gemini {
        providers.push(g);
    }
    if let Some(c) = claude {
        providers.push(c);
    }
    if let Some(o) = codex {
        providers.push(o);
    }
    json!({ "providers": providers })
}

fn prov(id: &str, state: &str, windows: Vec<Value>) -> Value {
    json!({ "id": id, "state": state, "windows": windows })
}

#[test]
fn quota_ranking_and_fallbacks() {
    let now = 1_000_000.0;
    let h = 3600.0;
    let d = 86_400.0;
    let none_working = |_: &str| 0usize;

    // 1. Reset today (within 48h) beats more quota left resetting later.
    let q = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![
                win("gemini", 300.0, 90.0, now + 4.0 * h),
                win("gemini", 10080.0, 40.0, now + 19.0 * h),
                // 3p bucket must be ignored.
                win("3p", 10080.0, 0.0, now + 1.0 * h),
            ],
        )),
        Some(prov(
            "claude",
            "available",
            vec![
                win("claude", 300.0, 90.0, now + 4.0 * h),
                win("claude", 10080.0, 95.0, now + 5.0 * d),
            ],
        )),
        None,
    );
    let (p, why) = choose_provider(&q, &none_working, now).unwrap();
    assert_eq!(p, "gemini");
    assert_eq!(why, "Gemini: 40% left, resets in 19 h");

    // 2. Both beyond 48h: higher percent left per day wins (60%/3d = 20%/d > 91%/7d = 13%/d).
    let q_rate = make_quota(
        Some(prov(
            "antigravity",
            "stale",
            vec![win("gemini", 10080.0, 91.0, now + 7.0 * d)],
        )),
        Some(prov(
            "claude",
            "stale",
            vec![win("claude", 10080.0, 60.0, now + 3.0 * d)],
        )),
        None,
    );
    let (p, why) = choose_provider(&q_rate, &none_working, now).unwrap();
    assert_eq!(p, "claude");
    assert!(why.starts_with("Claude: 60% left, resets in 3 d"), "{why}");

    // 3. A provider at a few percent (e.g. 3%) is still usable for workers (no 25% floor).
    let q_few = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![win("gemini", 10080.0, 3.0, now + 10.0 * h)],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 10080.0, 80.0, now + 5.0 * d)],
        )),
        None,
    );
    let (p, _) = choose_provider(&q_few, &none_working, now).unwrap();
    assert_eq!(p, "gemini");

    // 4. One used up: picks the other.
    let q_one_used = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![
                win("gemini", 300.0, 0.0, now + 2.0 * h),
                win("gemini", 10080.0, 50.0, now + 10.0 * h),
            ],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 10080.0, 40.0, now + 4.0 * d)],
        )),
        None,
    );
    let (p, _) = choose_provider(&q_one_used, &none_working, now).unwrap();
    assert_eq!(p, "claude");

    // 5. Both used up -> OpenAI fallback, and why says why.
    let q_both_used = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![win("gemini", 10080.0, 0.0, now + 5.0 * h)],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 300.0, 0.0, now + 2.0 * h)],
        )),
        Some(prov(
            "codex",
            "available",
            vec![win("codex", 10080.0, 72.0, now + 4.0 * d)],
        )),
    );
    let (p, why) = choose_provider(&q_both_used, &none_working, now).unwrap();
    assert_eq!(p, "openai");
    assert!(
        why.contains("OpenAI") && why.contains("Gemini and Claude used up"),
        "{why}"
    );

    // One percent is still something, less is used up, and a window without a figure says nothing.
    let mut q_fraction = q_both_used.clone();
    q_fraction["providers"][1]["windows"] = json!([win("claude", 10080.0, 1.0, now + 2.0 * h)]);
    let (p, why) = choose_provider(&q_fraction, &none_working, now).unwrap();
    assert_eq!((p, why.as_str()), ("claude", "Claude: 1% left, resets in 2 h"));
    q_fraction["providers"][1]["windows"] = json!([win("claude", 10080.0, 0.7, now + 2.0 * h)]);
    assert_eq!(choose_provider(&q_fraction, &none_working, now).unwrap().0, "openai");
    let left_out_now = |q: &Value| left_out(q, now).unwrap_or_default();
    let both = "Left out: Gemini (used up, resets in 5 h), Claude (used up, resets in 2 h).";
    assert_eq!(left_out_now(&q_fraction), both);

    // A provider's own refusal counts against a reading that says otherwise.
    let mut q_refused = q_few.clone();
    q_refused["providers"][0]["refused"] = json!({ "at": now, "until": now + 2_100.0 });
    assert_eq!(choose_provider(&q_refused, &none_working, now).unwrap().0, "claude");
    assert_eq!(
        left_out_now(&q_refused),
        "Left out: Gemini (refused for its limit, resets in 35 m)."
    );
    q_refused["providers"][1]["refused"] = json!({ "at": now, "until": null });
    let err = choose_provider(&q_refused, &none_working, now).unwrap_err();
    assert!(err.contains("Gemini and Claude are used up"), "{err}");
    let each = "Gemini (refused for its limit, resets in 35 m), Claude (refused for its limit, no reset time known), OpenAI (no \
                current quota reading).";
    assert!(err.contains(each), "{err}");
    let mut q_no_figure = q_both_used.clone();
    q_no_figure["providers"][1]["windows"][0]
        .as_object_mut()
        .unwrap()
        .remove("remainingPercent");
    let err = choose_provider(&q_no_figure, &none_working, now).unwrap_err();
    assert!(err.contains("Claude (no current quota reading)"), "{err}");

    // 6. All three used up -> error naming the first reset.
    let q_all_used = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![win("gemini", 10080.0, 0.0, now + 5.0 * h)],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 300.0, 0.0, now + 2.0 * h)],
        )),
        Some(prov(
            "codex",
            "available",
            vec![win("codex", 10080.0, 0.0, now + 9.0 * h)],
        )),
    );
    let err = choose_provider(&q_all_used, &none_working, now).unwrap_err();
    assert!(err.contains("Claude") && err.contains("2 h"), "{err}");

    // 7. A window without a weekly reading (short window only) ranks behind one with a weekly reading, before OpenAI.
    let q_no_weekly = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![win("gemini", 300.0, 90.0, now + 3.0 * h)],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 10080.0, 40.0, now + 5.0 * d)],
        )),
        Some(prov(
            "codex",
            "available",
            vec![win("codex", 10080.0, 99.0, now + 5.0 * d)],
        )),
    );
    assert_eq!(choose_provider(&q_no_weekly, &none_working, now).unwrap().0, "claude");
    let q_no_weekly_fallback = make_quota(
        Some(prov(
            "antigravity",
            "available",
            vec![win("gemini", 300.0, 90.0, now + 3.0 * h)],
        )),
        Some(prov(
            "claude",
            "available",
            vec![win("claude", 10080.0, 0.0, now + 5.0 * d)],
        )),
        Some(prov(
            "codex",
            "available",
            vec![win("codex", 10080.0, 99.0, now + 5.0 * d)],
        )),
    );
    assert_eq!(
        choose_provider(&q_no_weekly_fallback, &none_working, now).unwrap().0,
        "gemini"
    );

    // 8. Neither Gemini nor Claude has a reading -> error (R4).
    let q_empty = make_quota(
        Some(prov("antigravity", "unavailable", vec![])),
        Some(prov("claude", "unavailable", vec![])),
        Some(prov(
            "codex",
            "available",
            vec![win("codex", 10080.0, 99.0, now + 5.0 * d)],
        )),
    );
    let err = choose_provider(&q_empty, &none_working, now).unwrap_err();
    assert!(err.contains("provider") && err.contains("reason"), "{err}");

    // 9. Spread over running workers: Gemini ranks higher, but has 1 working worker -> picks Claude.
    let one_gemini = |p: &str| if p == "gemini" { 1 } else { 0 };
    assert_eq!(choose_provider(&q, &one_gemini, now).unwrap().0, "claude");
}

#[test]
fn a_refusal_is_known_without_any_figure() {
    let (now, d) = (1_000_000.0, 86_400.0);
    let none_working = |_: &str| 0usize;
    let refused_only = |id: &str, minutes: f64| {
        let mut provider = prov(id, "unavailable", vec![]);
        provider["refused"] = json!({ "at": now, "until": now + minutes * 60.0 });
        Some(provider)
    };
    let with_openai = |openai| make_quota(refused_only("antigravity", 35.0), refused_only("claude", 90.0), openai);
    let weekly = Some(prov(
        "codex",
        "available",
        vec![win("codex", 10080.0, 72.0, now + 4.0 * d)],
    ));
    assert_eq!(
        choose_provider(&with_openai(weekly), &none_working, now).unwrap().0,
        "openai"
    );
    let err = choose_provider(&with_openai(refused_only("codex", 120.0)), &none_working, now).unwrap_err();
    for part in [
        "first reset: Gemini in 35 m",
        "Claude (refused for its limit, resets in",
        "OpenAI (refused for its limit, resets in 2 h)",
    ] {
        assert!(err.contains(part), "{part}: {err}");
    }
    let one = make_quota(refused_only("antigravity", 35.0), None, None);
    let err = choose_provider(&one, &none_working, now).unwrap_err();
    assert!(
        err.contains("Gemini (refused for its limit, resets in 35 m), Claude (no current quota reading)"),
        "{err}"
    );
}

#[test]
fn request_worker_enforces_limits_effort_reasons_and_spread() {
    let dir = temp("flow");
    let brief = dir.join("brief.md");
    std::fs::write(&brief, "Do the bounded task.").unwrap();
    let write_threads = |list: Value| {
        std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
    };
    let now_ms = 1_000_000_000i64;
    let now = now_ms as f64 / 1000.0;
    let healthy_quota = || {
        Ok(make_quota(
            Some(prov(
                "antigravity",
                "available",
                vec![win("gemini", 10080.0, 95.0, now + 19.0 * 3600.0)],
            )),
            Some(prov(
                "claude",
                "available",
                vec![win("claude", 10080.0, 80.0, now + 5.0 * 86_400.0)],
            )),
            Some(prov(
                "codex",
                "available",
                vec![win("codex", 10080.0, 90.0, now + 5.0 * 86_400.0)],
            )),
        ))
    };

    write_threads(json!([
        { "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null, "status": "busy" },
        { "id": "w_done", "name": "Done", "provider": "gemini", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "idle" },
        { "id": "w_self", "name": "ChildWorker", "provider": "claude", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "busy" },
    ]));

    let manager = Tasks {
        dir: dir.join("tasks"),
        session_id: "m1".into(),
    };
    let worker_caller = Tasks {
        dir: dir.join("tasks"),
        session_id: "w_self".into(),
    };
    // Their delivery is open: no shell is here to record it with the first of them.
    let open =
        json!({ "owner": "m1", "at": now_ms, "request": "0", "events": [{ "event": "opened", "delivery": "1.0" }] });
    std::fs::write(dir.join("deliveries.jsonl"), format!("{open}\n")).unwrap();
    let mut pending = Vec::new();
    let mut posts: Vec<Value> = Vec::new();

    // A worker cannot open a worker.
    let err = request(
        &worker_caller,
        &json!({ "name": "Sub", "brief_file": brief.to_str().unwrap(), "delivers": "1.0" }),
        None,
        &mut pending,
        &mut healthy_quota.clone(),
        &mut |_| panic!("must not post"),
        now_ms,
    )
    .unwrap_err();
    assert!(err.contains("worker"), "{err}");

    // Provider without reason is refused (R2).
    let err = request(
        &manager,
        &json!({ "name": "W1", "brief_file": brief.to_str().unwrap(), "delivers": "1.0", "provider": "openai" }),
        None,
        &mut pending,
        &mut healthy_quota.clone(),
        &mut |_| panic!("must not post"),
        now_ms,
    )
    .unwrap_err();
    assert!(err.contains("reason"), "{err}");

    // Unreadable quota -> error asking for provider + reason (R4).
    let err = request(
        &manager,
        &json!({ "name": "W1", "brief_file": brief.to_str().unwrap(), "delivers": "1.0" }),
        None,
        &mut pending,
        &mut || Err("store failed".into()),
        &mut |_| panic!("must not post"),
        now_ms,
    )
    .unwrap_err();
    assert!(err.contains("store failed") && err.contains("reason"), "{err}");

    // Manager opens worker 2 (w_self is already busy on claude, w_done is idle and does not count).
    // Given effort "medium" is used as it is; provider picks gemini (0 working vs 1 on claude).
    let reply = request(
        &manager,
        &json!({ "name": "W2", "brief_file": brief.to_str().unwrap(), "delivers": "1.0", "reasoning_effort": "medium" }),
        None,
        &mut pending,
        &mut healthy_quota.clone(),
        &mut |b| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        },
        now_ms,
    )
    .unwrap();
    assert!(reply.contains("Gemini: 95% left, resets in 19 h"), "{reply}");
    assert_eq!(posts[0]["provider"], "gemini");
    assert_eq!(posts[0]["model"], "gemini-4-neon");
    assert_eq!(posts[0]["effort"], "medium");
    assert_eq!(posts[0]["role"], "worker");
    assert_eq!(posts[0]["why"], "Gemini: 95% left, resets in 19 h");
    let prompt = posts[0]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("Workers open nothing")
            && prompt.contains(
                "Fix only what the task names. Report any other fault you find with file, line and how it fails, and leave it alone."
            )
            && prompt.contains("Do the bounded task."),
        "{prompt}"
    );

    // Opening a 3rd worker within 60s counts the pending W2 (on gemini) + w_self (on claude) -> tie 1 vs 1 -> picks gemini.
    let reply3 = request(
        &manager,
        &json!({ "name": "W3", "brief_file": brief.to_str().unwrap(), "delivers": "1.0" }),
        None,
        &mut pending,
        &mut healthy_quota.clone(),
        &mut |b| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        },
        now_ms + 5_000,
    )
    .unwrap();
    assert!(reply3.contains("Gemini"), "{reply3}");
    assert_eq!(posts[1]["effort"], "low");

    // A 4th is refused, naming the 3 working ones; those only asked for a moment ago are the shell's to count.
    write_threads(json!([
        { "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null, "status": "busy" },
        { "id": "w_self", "name": "ChildWorker", "provider": "claude", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "busy" },
        { "id": "w2", "name": "W2", "provider": "gemini", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "background" },
        { "id": "w3", "name": "W3", "provider": "gemini", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "idle", "waitsFor": { "text": "the GitHub run \"CI\" of o/r", "since": "2026-12-30T14:05:00+02:00" } },
    ]));
    let err4 = request(
        &manager,
        &json!({ "name": "W4", "brief_file": brief.to_str().unwrap(), "delivers": "1.0" }),
        None,
        &mut pending,
        &mut healthy_quota.clone(),
        &mut |_| panic!("must not post 4th worker"),
        now_ms + 10_000,
    )
    .unwrap_err();
    assert!(
        err4.contains("ChildWorker") && err4.contains("W2") && err4.contains("\"W3\" (waits for the GitHub run"),
        "{err4}"
    );

    // Explicit provider + reason works when under the cap.
    write_threads(json!([
        { "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null, "status": "busy" },
        { "id": "w_self", "name": "ChildWorker", "provider": "claude", "openedBy": "m1", "parent": "m1", "role": "worker", "status": "busy" },
    ]));
    // Colours pasted from a console would make the shell drop the whole prompt: the worker gets the file instead.
    std::fs::write(&brief, "Fix this: \u{1b}[31merror\u{1b}[0m").unwrap();
    let reply_img = request(
        &manager,
        &json!({ "name": "Img", "brief_file": brief.to_str().unwrap(), "delivers": "1.0", "provider": "openai", "reason": "image" }),
        None,
        &mut pending,
        &mut || panic!("quota should not be read for explicit exception"),
        &mut |b| {
            posts.push(serde_json::from_slice(b).unwrap());
            true
        },
        now_ms + 70_000,
    )
    .unwrap();
    assert!(reply_img.contains("OpenAI: image"), "{reply_img}");
    assert_eq!(posts[2]["provider"], "openai");
    assert_eq!(posts[2]["model"], "gpt-6.2-sol");
    assert_eq!(posts[2]["why"], "OpenAI: image");
    let prompt = posts[2]["prompt"].as_str().unwrap();
    assert!(
        prompt.contains(brief.to_str().unwrap()) && !prompt.contains('\u{1b}'),
        "{prompt}"
    );

    // A worker the user moved to the top level is a manager: it may open workers.
    write_threads(json!([
        { "id": "w_self", "name": "Promoted", "provider": "claude", "openedBy": "m1", "parent": null, "role": "worker", "status": "busy" },
    ]));
    request(
        &worker_caller,
        &json!({ "name": "Own", "brief_file": brief.to_str().unwrap(), "delivers": "1.0" }),
        None,
        &mut Vec::new(),
        &mut healthy_quota.clone(),
        &mut |_| true,
        now_ms,
    )
    .unwrap();

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_name_that_does_not_fit_on_a_line_is_refused() {
    assert_eq!(refusal(&"n".repeat(120), "Do it"), None);
    assert!(refusal(&"n".repeat(121), "Do it").is_some_and(|why| why.contains("120")));
    assert!(refusal("two\nlines", "Do it").is_some());
    assert!(refusal("Docs", "\u{1b}[31m").is_some_and(|why| why.contains("prompt")));
}
