//! Audit round-2 regression tests (#899, #880, #879, #883, #902).

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::overview::Home;
use crate::testdir::TestDir;

use super::gemini::NullGeminiDbReader;
use super::store::Ledger;
use super::windows::QuotaReading;
use super::{LedgerConfig, ProviderQuotaReadings, ThreadsSnapshot, UsageLedger, LEDGER_FILE};

// 2026-12-28T10:00:00Z
const HOUR_10: i64 = 1_798_452_000;
const HOUR_11: i64 = HOUR_10 + 3600;
const HOUR_12: i64 = HOUR_10 + 7200;
const HOUR_13: i64 = HOUR_10 + 10_800;

fn asst(ts: &str, id: &str, model: &str, input: u64, output: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "message": {
            "id": id,
            "model": model,
            "usage": { "input_tokens": input, "cache_read_input_tokens": 0, "output_tokens": output }
        }
    })
    .to_string()
}

fn controlled_clock(start_sec: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let tick = Arc::new(AtomicI64::new(start_sec * 1000));
    Arc::new(move || tick.fetch_add(10, Ordering::Relaxed))
}

fn provider<'a>(resp: &'a Value, id: &str) -> &'a Value {
    resp["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

fn wait_ready(ul: &UsageLedger, now: i64) -> Value {
    for _ in 0..100 {
        let resp = ul.query_usage(24, &ProviderQuotaReadings::default(), &ThreadsSnapshot::default(), now);
        if resp["filling"] == false {
            return resp;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("initial fill did not complete");
}

fn lock_exclusive(path: &std::path::Path) -> std::fs::File {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    opts.open(path).unwrap()
}

#[test]
fn round2_1_concurrent_captures_fail_then_deleted_then_retry_saves_both() {
    let dir = TestDir::new();
    let f1 = dir.write(
        "projects/p1/cap-a.jsonl",
        asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10) + "\n",
    );
    let f2 = dir.write(
        "projects/p1/cap-b.jsonl",
        asst("2026-12-28T12:15:00Z", "m2", "claude-opus-5-6", 200, 20) + "\n",
    );
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(controlled_clock(HOUR_13))
    .with_retry_backoff(Duration::from_millis(40));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append to both files, hold lock so both concurrent captures fail to save, then delete both files.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/cap-a.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m1b", "claude-opus-5-6", 150, 15),
        ),
    );
    dir.write(
        "projects/p1/cap-b.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:15:00Z", "m2", "claude-opus-5-6", 200, 20),
            asst("2026-12-28T12:25:00Z", "m2b", "claude-opus-5-6", 250, 25),
        ),
    );
    let held = lock_exclusive(&ledger_path.with_extension("json.lock"));
    let ul_a = ul.clone();
    let ul_b = ul.clone();
    let ta = std::thread::spawn(move || {
        ul_a.capture_session(
            "cap-a",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_13 + 5) * 1000,
        )
    });
    let tb = std::thread::spawn(move || {
        ul_b.capture_session(
            "cap-b",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_13 + 6) * 1000,
        )
    });
    assert!(ta.join().unwrap().is_err());
    assert!(tb.join().unwrap().is_err());

    // Delete both source files before releasing the lock.
    std::fs::remove_file(&f1).unwrap();
    std::fs::remove_file(&f2).unwrap();
    drop(held);

    // Worker automatically retries after backoff and persists BOTH deleted conversations (#899).
    let mut ok = false;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(25));
        let disk = Ledger::load(&ledger_path).unwrap();
        let a = disk
            .files
            .get("cap-a")
            .and_then(|f| f.buckets.get(&HOUR_12.to_string()))
            .and_then(|m| m.get("claude-opus-5-6"))
            .map(|b| b.requests);
        let b = disk
            .files
            .get("cap-b")
            .and_then(|f| f.buckets.get(&HOUR_12.to_string()))
            .and_then(|m| m.get("claude-opus-5-6"))
            .map(|b| b.requests);
        if a == Some(2) && b == Some(2) {
            ok = true;
            break;
        }
    }
    ul.stop();
    assert!(ok, "both failed concurrent captures must be persisted on worker retry");
}

#[test]
fn round2_1_query_save_failure_wakes_worker_for_automatic_retry() {
    let dir = TestDir::new();
    dir.write(
        "projects/p1/q1.jsonl",
        asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10) + "\n",
    );
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(controlled_clock(HOUR_13))
    .with_retry_backoff(Duration::from_millis(40));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Worker is now idle/sleeping. Hold lock, append to file, call query_usage (save fails), then release lock.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/q1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    let held = lock_exclusive(&ledger_path.with_extension("json.lock"));
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13,
    );
    assert_eq!(
        Ledger::load(&ledger_path).unwrap().files["q1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        1
    );
    drop(held);

    // With nothing else happening, the woken worker retries by itself and writes 2 requests to disk (#899).
    let mut persisted = false;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(25));
        if Ledger::load(&ledger_path).unwrap().files["q1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests
            == 2
        {
            persisted = true;
            break;
        }
    }
    ul.stop();
    assert!(persisted, "worker must wake and retry failed query save automatically");
}

#[test]
fn round2_1_two_host_stale_cache_does_not_resurrect_removed_hour() {
    let dir = TestDir::new();
    let h10 = asst("2026-12-28T10:10:00Z", "m10", "claude-opus-5-6", 100, 10);
    let h11a = asst("2026-12-28T11:10:00Z", "m11a", "claude-opus-5-6", 200, 20);
    let h11b = asst("2026-12-28T11:20:00Z", "m11b", "claude-opus-5-6", 300, 30);
    dir.write("projects/p1/s1.jsonl", format!("{h10}\n{h11a}\n"));
    dir.write(
        "projects/p1/s2.jsonl",
        asst("2026-12-28T11:05:00Z", "s2m1", "claude-opus-5-6", 50, 5) + "\n",
    );

    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let cfg = LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    };

    // Host A caches s1 with both 10:00 and 11:00.
    let host_a = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(controlled_clock(HOUR_12));
    host_a.configure(cfg.clone());
    wait_ready(&host_a, HOUR_12);

    // Host B starts on the same ledger.
    let host_b = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(controlled_clock(HOUR_12 + 10));
    host_b.configure(cfg);
    wait_ready(&host_b, HOUR_12 + 10);

    // s1 shrinks to remove 10:00; Host B rebuilds (only 11:00), then s1 appends in 11:00 and Host B scans from 11:00.
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{h11a}\n"));
    let _ = host_b.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 20,
    );
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{h11a}\n{h11b}\n"));
    let _ = host_b.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 30,
    );

    let after_b = Ledger::load(&ledger_path).unwrap();
    assert!(!after_b.files["s1"].buckets.contains_key(&HOUR_10.to_string()));
    assert_eq!(after_b.files["s1"].scanned_from, Some(HOUR_11));

    // Host A (whose in-memory cache still holds s1's old 10:00) captures s2: disk must NOT resurrect s1's 10:00 (#880).
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/s2.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T11:05:00Z", "s2m1", "claude-opus-5-6", 50, 5),
            asst("2026-12-28T11:25:00Z", "s2m2", "claude-opus-5-6", 60, 6),
        ),
    );
    assert!(host_a
        .capture_session(
            "s2",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_12 + 40) * 1000,
        )
        .unwrap());

    let after_a = Ledger::load(&ledger_path).unwrap();
    assert!(
        !after_a.files["s1"].buckets.contains_key(&HOUR_10.to_string()),
        "stale Host A cache must not resurrect removed 10:00 hour for s1"
    );
    assert_eq!(
        after_a.files["s2"].buckets[&HOUR_11.to_string()]["claude-opus-5-6"].requests,
        2
    );
    host_a.stop();
    host_b.stop();
}

#[test]
fn round2_2_equal_size_and_replaced_end_plus_growth_detected_as_rewrites() {
    let dir = TestDir::new();
    let pad = json!({ "type": "user", "message": { "content": "x".repeat(2048) } }).to_string();
    let h10_100 = asst("2026-12-28T10:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let h10_777 = asst("2026-12-28T10:10:00Z", "m1", "claude-opus-5-6", 777, 10);
    let h11_200 = asst("2026-12-28T11:10:00Z", "m2", "claude-opus-5-6", 200, 20);
    assert_eq!(h10_100.len(), h10_777.len());

    dir.write("projects/p1/rw.jsonl", format!("{pad}\n{h10_100}\n{h11_200}\n"));
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(controlled_clock(HOUR_12));
    ul.configure(LedgerConfig {
        ledger_file: dir.path().join("profile").join(LEDGER_FILE),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_12);

    // Case 1 (#879): 2 KiB unchanged start, equal file size, new mtime, 100 -> 777 in hour 10.
    std::thread::sleep(Duration::from_millis(20));
    dir.write("projects/p1/rw.jsonl", format!("{pad}\n{h10_777}\n{h11_200}\n"));
    let r1 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 10,
    );
    let h10_cell = provider(&r1, "claude")["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["hour"] == HOUR_10)
        .unwrap();
    assert_eq!(h10_cell["input"], 777);

    // Case 2 (#879): 2 KiB unchanged start, file GREW, but previous end (11:00 line) was replaced AND 10:00 changed to 888.
    std::thread::sleep(Duration::from_millis(20));
    let h10_888 = asst("2026-12-28T10:10:00Z", "m1", "claude-opus-5-6", 888, 10);
    let h11_rep = asst("2026-12-28T11:10:00Z", "m2", "claude-opus-5-6", 3333, 20);
    let h11_new = asst("2026-12-28T11:20:00Z", "m3", "claude-opus-5-6", 444, 40);
    dir.write(
        "projects/p1/rw.jsonl",
        format!("{pad}\n{h10_888}\n{h11_rep}\n{h11_new}\n"),
    );
    let r2 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 20,
    );
    let cells = provider(&r2, "claude")["cells"].as_array().unwrap();
    assert_eq!(cells.iter().find(|c| c["hour"] == HOUR_10).unwrap()["input"], 888);
    assert_eq!(cells.iter().find(|c| c["hour"] == HOUR_11).unwrap()["input"], 3777);
    ul.stop();
}

#[test]
fn round2_3_rescan_without_boundaries_clears_marks_so_resplit_runs_when_readings_return() {
    let dir = TestDir::new();
    let end_1 = HOUR_12 + 900; // 12:15:00Z
    let m10 = asst("2026-12-28T12:10:00Z", "m1", "gpt-6.2-sol", 100_000, 10_000);
    let m30 = asst("2026-12-28T12:30:00Z", "m2", "gpt-6.2-sol", 100_000, 10_000);
    dir.write("projects/p1/s1.jsonl", format!("{m10}\n"));

    let with_quota = ProviderQuotaReadings {
        openai: vec![QuotaReading {
            at: (HOUR_12 + 300) as f64,
            used: 50.0,
            reset: end_1 as f64,
        }],
        ..ProviderQuotaReadings::default()
    };
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(move || with_quota.clone()),
        || {},
    )
    .with_clock(controlled_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: dir.path().join("profile").join(LEDGER_FILE),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append 12:30 while quota readings are unavailable -> hour 12 rescanned without boundaries (clears 12:15 mark).
    std::thread::sleep(Duration::from_millis(20));
    dir.write("projects/p1/s1.jsonl", format!("{m10}\n{m30}\n"));
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13 + 10,
    );

    // Now quota readings return -> hour 12 MUST resplit at 12:15 (#883).
    let restored = ProviderQuotaReadings {
        openai: vec![QuotaReading {
            at: (HOUR_12 + 300) as f64,
            used: 50.0,
            reset: end_1 as f64,
        }],
        ..ProviderQuotaReadings::default()
    };
    let resp = ul.query_usage(24, &restored, &ThreadsSnapshot::default(), HOUR_13 + 20);
    let cells = provider(&resp, "openai")["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert!(cells[0].get("since").is_none());
    assert!((cells[0]["percent"].as_f64().unwrap() - 50.0).abs() < 1e-6);
    assert_eq!(cells[1]["since"], end_1);
    assert!(cells[1]["percent"].is_null());
    ul.stop();
}

#[test]
fn round2_flush_serialization_keeps_all_concurrent_captures_visible() {
    for round in 0..5 {
        let dir = TestDir::new();
        let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
        let ul = UsageLedger::new(
            Arc::new(NullGeminiDbReader),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(controlled_clock(HOUR_13));
        ul.configure(LedgerConfig {
            ledger_file: ledger_path,
            homes: vec![Home {
                provider: "claude".into(),
                home: dir.path().to_path_buf(),
            }],
            agy_home: None,
        });
        wait_ready(&ul, HOUR_13);

        let count = 16usize;
        let mut paths = Vec::with_capacity(count);
        for i in 0..count {
            let sid = format!("r{round}-c{i}");
            let p = dir.write(
                &format!("projects/p1/{sid}.jsonl"),
                asst("2026-12-28T12:10:00Z", &format!("m-{i}"), "claude-opus-5-6", 100, 10) + "\n",
            );
            paths.push((sid, p));
        }

        let barrier = Arc::new(std::sync::Barrier::new(count));
        let handles: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, (sid, _))| {
                let ul = ul.clone();
                let sid = sid.clone();
                let b = barrier.clone();
                std::thread::spawn(move || {
                    b.wait();
                    ul.capture_session(
                        &sid,
                        &ProviderQuotaReadings::default(),
                        &ThreadsSnapshot::default(),
                        (HOUR_13 + 10) * 1000 + i as i64,
                    )
                    .unwrap()
                })
            })
            .collect();
        for h in handles {
            assert!(h.join().unwrap());
        }

        // Delete every transcript right after capture; the same UsageLedger instance must still show all of them (#899).
        for (_, p) in &paths {
            std::fs::remove_file(p).unwrap();
        }
        let resp = ul.query_usage(
            24,
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 + 30,
        );
        let seen: std::collections::BTreeSet<&str> = provider(&resp, "claude")["cells"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["thread"].as_str())
            .collect();
        for (sid, _) in &paths {
            assert!(seen.contains(sid.as_str()), "round {round} missing {sid}");
        }
        ul.stop();
    }
}
