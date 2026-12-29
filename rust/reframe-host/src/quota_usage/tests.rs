use super::*;
use serde_json::json;

#[test]
fn parse_hours_validates_range_and_default() {
    assert_eq!(parse_hours(&json!({})).unwrap(), 24);
    assert_eq!(parse_hours(&json!({ "hours": null })).unwrap(), 24);
    assert_eq!(parse_hours(&json!({ "hours": 1 })).unwrap(), 1);
    assert_eq!(parse_hours(&json!({ "hours": 840 })).unwrap(), 840);
    assert!(parse_hours(&json!({ "hours": 0 })).is_err());
    assert!(parse_hours(&json!({ "hours": 841 })).is_err());
    assert!(parse_hours(&json!({ "hours": "24" })).is_err());
}

#[test]
fn load_threads_maps_conversation_ids_and_detects_wsl() {
    let dir = std::env::temp_dir().join(format!("reframe-host-qu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = json!({
        "updated": "2026-12-28T13:05:10.250Z",
        "threads": [
            { "id": "t1", "name": "Alpha", "provider": "openai", "conversationId": "c-1", "folder": "D:/work/app" },
            { "id": "t2", "name": "Linux", "provider": "claude", "conversationId": "c-2", "folder": r"\\wsl.localhost\Ubuntu\home\dev" }
        ]
    });
    std::fs::write(dir.join("threads.json"), threads.to_string()).unwrap();

    let snap = load_threads(&dir);
    assert!(snap.has_wsl);
    assert_eq!(snap.updated_ms, Some(1_798_463_110_250));
    assert_eq!(snap.threads["c-1"].name.as_deref(), Some("Alpha"));
    assert_eq!(snap.threads["c-1"].provider.as_deref(), Some("openai"));
    assert!(!snap.threads["c-1"].is_wsl);
    assert!(snap.threads["c-2"].is_wsl);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_quota_readings_maps_all_three_weekly_windows() {
    let dir = std::env::temp_dir().join(format!("reframe-host-qu-quota-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("quota.json");
    let store = json!({
        "schema": 1,
        "providers": {
            "codex": { "history": { "codex:10080": [{ "at": 1000.0, "used": 25.0, "reset": 605800.0 }] } },
            "claude": { "history": { "claude:10080": [{ "at": 1000.0, "used": 40.0, "reset": 605800.0 }] } },
            "antigravity": { "history": { "gemini:10080": [{ "at": 1000.0, "used": 10.0, "reset": 605800.0 }] } }
        }
    });
    std::fs::write(&file, store.to_string()).unwrap();

    let readings = load_quota_readings(&file);
    assert_eq!(readings.openai.len(), 1);
    assert_eq!(readings.openai[0].used, 25.0);
    assert_eq!(readings.claude.len(), 1);
    assert_eq!(readings.claude[0].used, 40.0);
    assert_eq!(readings.gemini.len(), 1);
    assert_eq!(readings.gemini[0].used, 10.0);

    let _ = std::fs::remove_dir_all(&dir);
}

fn rfc3339_utc(unix_sec: i64) -> String {
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let days = unix_sec.div_euclid(86_400);
    let secs = unix_sec.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let h = secs / 3600;
    let min = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

#[test]
fn round3_879_rename_replaced_file_detected_by_windows_file_identity() {
    use reframe_transcripts::usage_ledger::store::Ledger;
    use reframe_transcripts::usage_ledger::{now_unix_sec, LedgerConfig};
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!("reframe-host-r3-879-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let proj = dir.join("projects").join("p1");
    std::fs::create_dir_all(&proj).unwrap();

    let now_sec = now_unix_sec();
    let hour_now = now_sec.div_euclid(3600) * 3600;
    let hour_10 = hour_now - 7200;
    let hour_11 = hour_now - 3600;

    let pad = format!(r#"{{"type":"user","text":"{}"}}"#, "x".repeat(2048));
    let asst = |ts_sec: i64, id: &str, inp: u64, out: u64| {
        format!(
            r#"{{"type":"assistant","timestamp":"{}","message":{{"id":"{id}","model":"claude-opus-5-6","usage":{{"input_tokens":{inp},"output_tokens":{out}}}}}}}"#,
            rfc3339_utc(ts_sec)
        )
    };

    let tx = proj.join("rep-1.jsonl");
    let v1 = format!(
        "{pad}\n{}\n{pad}\n{}\n{pad}\n",
        asst(hour_10 + 600, "m1", 100, 10),
        asst(hour_11 + 600, "m2", 50, 5),
    );
    std::fs::write(&tx, &v1).unwrap();

    let ledger_file = dir.join("quota-usage.json");
    let ul = new_ledger(dir.clone(), dir.join("quota.json"));
    ul.configure(LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.clone(),
        }],
        agy_home: None,
    });

    for _ in 0..80 {
        let v = ul.query_usage(
            24,
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            now_sec,
        );
        if !v["filling"].as_bool().unwrap_or(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let disk1 = Ledger::load(&ledger_file).unwrap();
    let entry1 = &disk1.files["rep-1"];
    assert_ne!(entry1.volume_serial, 0);
    assert_ne!(entry1.file_index, 0);
    assert_eq!(entry1.buckets[&hour_10.to_string()]["claude-opus-5-6"].input, 100);
    assert_eq!(entry1.buckets[&hour_11.to_string()]["claude-opus-5-6"].input, 50);

    // Auditor's case (#879): same 2 KiB pads at start, between, and at prev.size; middle 100 -> 777 (same width),
    // plus a new 11:20 request appended; swapped in by fs::rename over the transcript.
    let tmp = proj.join("rep-1.jsonl.new");
    let v2 = format!(
        "{pad}\n{}\n{pad}\n{}\n{pad}\n{}\n",
        asst(hour_10 + 600, "m1", 777, 10),
        asst(hour_11 + 600, "m2", 50, 5),
        asst(hour_11 + 1200, "m3", 25, 2),
    );
    std::fs::write(&tmp, &v2).unwrap();
    std::fs::rename(&tmp, &tx).unwrap();

    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        now_sec,
    );
    let disk2 = Ledger::load(&ledger_file).unwrap();
    let entry2 = &disk2.files["rep-1"];
    assert_ne!(
        (entry1.volume_serial, entry1.file_index),
        (entry2.volume_serial, entry2.file_index)
    );
    assert_eq!(
        entry2.buckets[&hour_10.to_string()]["claude-opus-5-6"].input,
        777,
        "renamed replacement file must trigger full rescan from default_cutoff"
    );
    assert_eq!(entry2.buckets[&hour_11.to_string()]["claude-opus-5-6"].input, 75);

    ul.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn round5_899_overview_configure_other_cache_path_and_letter_case_keep_profile_record() {
    use crate::services::Services;
    use reframe_transcripts::usage_ledger::now_unix_sec;
    use reframe_transcripts::usage_ledger::store::Ledger;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!("reframe-host-r5-899-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile_dir = dir.join("profile");
    let home_dir = dir.join("claude-home");
    let other_cache_dir = dir.join("other-cache");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::create_dir_all(home_dir.join("projects").join("p1")).unwrap();
    std::fs::create_dir_all(&other_cache_dir).unwrap();

    let now_sec = now_unix_sec();
    let hour_now = now_sec.div_euclid(3600) * 3600;
    let tx = home_dir.join("projects").join("p1").join("s1.jsonl");
    let line1 = format!(
        r#"{{"type":"assistant","timestamp":"{}","message":{{"id":"m1","model":"claude-opus-5-6","usage":{{"input_tokens":100,"output_tokens":10}}}}}}"#,
        rfc3339_utc(hour_now - 1800)
    );
    let line2 = format!(
        r#"{{"type":"assistant","timestamp":"{}","message":{{"id":"m2","model":"claude-opus-5-6","usage":{{"input_tokens":250,"output_tokens":25}}}}}}"#,
        rfc3339_utc(hour_now - 1200)
    );
    std::fs::write(&tx, format!("{line1}\n")).unwrap();

    let svc = Services::new(profile_dir.join("quota.json"));
    let call = |method: &str, params: Value| {
        let (tx_ch, rx) = mpsc::channel();
        svc.request("overview", method, &params, move |res| {
            let _ = tx_ch.send(res);
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap()
    };

    let cache1 = profile_dir.join("overview-cache.json");
    let home_str = home_dir.to_string_lossy().to_string();
    call(
        "configure",
        json!({ "cache": cache1.to_string_lossy(), "homes": [{ "provider": "claude", "home": home_str }] }),
    )
    .unwrap();
    for _ in 0..80 {
        let resp = call("usage", json!({ "hours": 24 })).unwrap();
        if !resp["filling"].as_bool().unwrap_or(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    // Append second request, hold the profile record's lock, capture fails, delete transcript.
    std::thread::sleep(Duration::from_millis(2));
    std::fs::write(&tx, format!("{line1}\n{line2}\n")).unwrap();
    let ledger_file = profile_dir.join(LEDGER_FILE);
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let held = opts.open(ledger_file.with_extension("json.lock")).unwrap();
    assert!(call("capture", json!({ "sessionId": "s1" })).is_err());
    std::fs::remove_file(&tx).unwrap();

    // Call overview.configure with another cache path, and then with the same path in different letter case.
    let cache2 = other_cache_dir.join("alt-cache.json");
    call(
        "configure",
        json!({ "cache": cache2.to_string_lossy(), "homes": [{ "provider": "claude", "home": home_str }] }),
    )
    .unwrap();
    let cache1_upper = cache1.to_string_lossy().to_uppercase();
    call(
        "configure",
        json!({ "cache": cache1_upper, "homes": [{ "provider": "claude", "home": home_str }] }),
    )
    .unwrap();

    // Release lock and flush via overview.usage: pending deleted request lands in profile's record, never other_cache.
    drop(held);
    let _ = call("usage", json!({ "hours": 24 })).unwrap();
    let disk = Ledger::load(&ledger_file).unwrap();
    let b = &disk.files["s1"].buckets[&((hour_now - 1800).div_euclid(3600) * 3600).to_string()]["claude-opus-5-6"];
    assert_eq!(b.requests, 2);
    assert_eq!(b.input, 350);
    assert!(
        !other_cache_dir.join(LEDGER_FILE).exists(),
        "quota-usage.json must stay in the profile folder, never move to another cache path"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
