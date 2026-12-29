//! Audit regression tests for items 1–11 (#900, #879, #878, #877, #876, #885, #880, #899, #884, #881, #883, #886).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::overview::Home;
use crate::testdir::TestDir;

use super::claude::{scan_claude_transcript, ScanMode};
use super::gemini::{scan_gemini_db, GeminiDbError, GeminiDbReader, NullGeminiDbReader};
use super::store::{Bucket, FileLedger, Ledger, ThreadRecord};
use super::windows::{QuotaReading, WEEKLY_WINDOW_SECS};
use super::{
    build_usage_response, LedgerConfig, ProviderQuotaReadings, ThreadMetaInput, ThreadsSnapshot, UsageLedger,
    LEDGER_FILE,
};

// 2026-12-28T12:00:00Z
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

fn compact_boundary(ts: &str) -> String {
    json!({ "type": "system", "subtype": "compact_boundary", "timestamp": ts }).to_string()
}

fn provider<'a>(resp: &'a Value, id: &str) -> &'a Value {
    resp["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

fn test_clock(start_sec: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let tick = Arc::new(AtomicI64::new(start_sec * 1000));
    Arc::new(move || tick.fetch_add(10, Ordering::Relaxed))
}

fn wait_ready(ul: &UsageLedger, now: i64) -> Value {
    for _ in 0..100 {
        let resp = ul.query_usage(24, &ProviderQuotaReadings::default(), &ThreadsSnapshot::default(), now);
        if resp["filling"] == false {
            return resp;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("initial fill did not complete");
}

#[test]
fn audit_1_preserved_old_line_across_two_compactions_does_not_hide_moved_history() {
    let dir = TestDir::new();
    let msg_a = asst("2026-12-28T11:55:00Z", "msg-a", "claude-opus-5-6", 100, 10);
    let msg_b = asst("2026-12-28T12:10:00Z", "msg-b", "claude-opus-5-6", 200, 20);
    let msg_c = asst("2026-12-28T12:20:00Z", "msg-c", "claude-opus-5-6", 300, 30);
    let msg_d = asst("2026-12-28T12:35:00Z", "msg-d", "claude-opus-5-6", 400, 40);

    // Step 1: A (11:55) and B (12:10) in transcript.
    dir.write("projects/p1/s1.jsonl", format!("{msg_a}\n{msg_b}\n"));
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: dir.path().join("profile").join(LEDGER_FILE),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    let r1 = wait_ready(&ul, HOUR_12 + 900);
    let c1 = provider(&r1, "claude")["cells"].as_array().unwrap();
    assert_eq!(c1.iter().find(|c| c["hour"] == HOUR_12).unwrap()["requests"], 1);

    // Step 2 (#900): compaction 1 preserves A (11:55) in transcript, moves B (12:10) to history, adds C (12:20).
    std::thread::sleep(std::time::Duration::from_millis(2));
    let b1 = compact_boundary("2026-12-28T12:15:00Z");
    dir.write("projects/p1/s1/history/history.jsonl", format!("{msg_b}\n"));
    dir.write("projects/p1/s1.jsonl", format!("{msg_a}\n{b1}\n{msg_c}\n"));
    let r2 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 1500,
    );
    let h12_2 = provider(&r2, "claude")["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["hour"] == HOUR_12)
        .unwrap();
    assert_eq!(h12_2["requests"], 2);
    assert_eq!(h12_2["input"], 500); // B (200) + C (300)

    // Step 3: compaction 2 moves preserved A (11:55) + b1 + C (12:20) into history BEHIND B (12:10), adds D (12:35).
    std::thread::sleep(std::time::Duration::from_millis(2));
    let b2 = compact_boundary("2026-12-28T12:30:00Z");
    dir.write(
        "projects/p1/s1/history/history.jsonl",
        format!("{msg_b}\n{msg_a}\n{b1}\n{msg_c}\n"),
    );
    dir.write("projects/p1/s1.jsonl", format!("{b2}\n{msg_d}\n"));
    let r3 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 2400,
    );
    let h12_3 = provider(&r3, "claude")["cells"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["hour"] == HOUR_12)
        .unwrap();
    assert_eq!(h12_3["requests"], 3);
    assert_eq!(h12_3["input"], 900); // B (200) + C (300) + D (400)
}

#[test]
fn audit_1_rewritten_transcript_rebuilds_and_moves_last_hour_back() {
    let dir = TestDir::new();
    let h10_old = asst("2026-12-28T10:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let h11_old = asst("2026-12-28T11:10:00Z", "m2", "claude-opus-5-6", 200, 20);
    dir.write("projects/p1/s1.jsonl", format!("{h10_old}\n{h11_old}\n"));

    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    let r1 = wait_ready(&ul, HOUR_12);
    assert_eq!(provider(&r1, "claude")["cells"].as_array().unwrap().len(), 2);

    // Rewrite file (shorter, no history growth) with corrected 10:00 and NO 11:00 (#879).
    std::thread::sleep(std::time::Duration::from_millis(2));
    let h10_new = asst("2026-12-28T10:15:00Z", "m3", "claude-opus-5-6", 777, 77);
    dir.write("projects/p1/s1.jsonl", format!("{h10_new}\n"));
    let r2 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_12 + 60,
    );
    let cells = provider(&r2, "claude")["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 1);
    assert_eq!(cells[0]["hour"], HOUR_10);
    assert_eq!(cells[0]["input"], 777);
    let saved = Ledger::load(&ledger_path).unwrap();
    assert_eq!(saved.files["s1"].last_hour, Some(HOUR_10));
}

#[test]
fn audit_2_final_usage_wins_over_larger_earlier_interim_count() {
    let dir = TestDir::new();
    // Earlier line has larger output (20), final line has smaller output (10): U1 requires the final line (#878).
    let earlier = asst("2026-12-28T11:59:55Z", "msg-x", "claude-opus-5-6", 500, 20);
    let final_line = asst("2026-12-28T12:00:05Z", "msg-x", "claude-opus-5-6", 100, 10);
    let path = dir.write("projects/p1/s1.jsonl", format!("{earlier}\n{final_line}\n"));
    let scan = scan_claude_transcript(&path, HOUR_11, &[], ScanMode::FullWithHistory).unwrap();
    let b = &scan.buckets[&(HOUR_11, HOUR_11)]["claude-opus-5-6"];
    assert_eq!(b.requests, 1);
    assert_eq!(b.input, 100);
    assert_eq!(b.output, 10);
}

#[test]
fn audit_3_forked_from_lines_are_skipped_while_new_turns_count() {
    let dir = TestDir::new();
    let copied = json!({
        "type": "assistant",
        "timestamp": "2026-12-28T12:05:00Z",
        "forkedFrom": { "sessionId": "orig-session" },
        "message": { "id": "m-copied", "model": "claude-opus-5-6", "usage": { "input_tokens": 900, "output_tokens": 90 } }
    })
    .to_string();
    let fresh = asst("2026-12-28T12:10:00Z", "m-fresh", "claude-opus-5-6", 150, 15);
    let path = dir.write("projects/p1/forked.jsonl", format!("{copied}\n{fresh}\n"));
    let scan = scan_claude_transcript(&path, HOUR_12, &[], ScanMode::FullWithHistory).unwrap();
    let b = &scan.buckets[&(HOUR_12, HOUR_12)]["claude-opus-5-6"];
    assert_eq!(b.requests, 1);
    assert_eq!(b.input, 150);
    assert_eq!(b.output, 15);
}

#[test]
fn audit_4_move_does_not_double_count_and_no_paths_or_account_markers_persisted() {
    let dir = TestDir::new();
    let home_root = dir.path().join("Users").join("acct_marker_user").join(".claude");
    let main_rel = "Users/acct_marker_user/.claude/projects/acct_marker_proj/sess-move.jsonl";
    let sub_rel = "Users/acct_marker_user/.claude/projects/acct_marker_proj/sess-move/subagents/agent-a.jsonl";
    dir.write(
        main_rel,
        asst("2026-12-28T12:10:00Z", "m1", "gpt-6.2-sol", 300, 30) + "\n",
    );
    dir.write(
        sub_rel,
        asst("2026-12-28T12:12:00Z", "m2", "gpt-6-luna", 100, 10) + "\n",
    );

    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: home_root,
        }],
        agy_home: None,
    });
    let r1 = wait_ready(&ul, HOUR_13);
    assert_eq!(provider(&r1, "openai")["cells"].as_array().unwrap().len(), 2);

    // No path or account marker anywhere in quota-usage.json (#885).
    let raw = std::fs::read_to_string(&ledger_path).unwrap();
    assert!(!raw.contains("acct_marker_user"));
    assert!(!raw.contains("acct_marker_proj"));
    assert!(!raw.contains("projects"));

    // Move main transcript + helper to another project folder; counts must NOT double (#876).
    let moved_main = "Users/acct_marker_user/.claude/projects/moved_proj/sess-move.jsonl";
    let moved_sub = "Users/acct_marker_user/.claude/projects/moved_proj/sess-move/subagents/agent-a.jsonl";
    dir.write(
        moved_main,
        asst("2026-12-28T12:10:00Z", "m1", "gpt-6.2-sol", 300, 30) + "\n",
    );
    dir.write(
        moved_sub,
        asst("2026-12-28T12:12:00Z", "m2", "gpt-6-luna", 100, 10) + "\n",
    );
    std::fs::remove_file(dir.path().join(main_rel)).unwrap();
    std::fs::remove_file(dir.path().join(sub_rel)).unwrap();

    let r2 = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13 + 60,
    );
    let cells = provider(&r2, "openai")["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert_eq!(
        cells.iter().find(|c| c["model"] == "gpt-6.2-sol").unwrap()["requests"],
        1
    );
    assert_eq!(
        cells.iter().find(|c| c["model"] == "gpt-6-luna").unwrap()["requests"],
        1
    );
}

#[test]
fn audit_5_same_second_ms_tie_keeps_disk_and_later_start_wins_for_files_and_names() {
    let t_ms = HOUR_13 * 1000;
    let make_ledger = |ms: i64, req: u64, name: &str| {
        let mut l = Ledger::default();
        let mut fl = FileLedger {
            provider_hint: "claude".into(),
            session_id: "s1".into(),
            updated_at_ms: ms,
            scanned_from: Some(HOUR_12),
            ..FileLedger::default()
        };
        fl.buckets.insert(
            HOUR_12.to_string(),
            BTreeMap::from([(
                "claude-opus-5-6".into(),
                Bucket {
                    requests: req,
                    input: req * 100,
                    ..Bucket::default()
                },
            )]),
        );
        l.files.insert("s1".into(), fl);
        l.threads.insert(
            "s1".into(),
            ThreadRecord {
                name: Some(name.into()),
                provider: Some("claude".into()),
                updated_at_ms: ms,
            },
        );
        l
    };

    // B started at t+50ms (2 requests, "New") and saved first.
    let mut disk = make_ledger(t_ms + 50, 2, "New");
    // A started earlier in the same second at t+10ms (1 request, "Old") and commits later: must NOT overwrite B.
    let older = make_ledger(t_ms + 10, 1, "Old");
    disk.merge_from(&older);
    assert_eq!(
        disk.files["s1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        2
    );
    assert_eq!(disk.threads["s1"].name.as_deref(), Some("New"));

    // C tied at exact same millisecond t+50ms: disk wins on tie (#880).
    let tied = make_ledger(t_ms + 50, 99, "Tied");
    disk.merge_from(&tied);
    assert_eq!(
        disk.files["s1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        2
    );
    assert_eq!(disk.threads["s1"].name.as_deref(), Some("New"));
}

#[test]
fn audit_6_transient_read_error_fails_load_and_failed_save_stays_dirty_until_retry() {
    let dir = TestDir::new();
    // Directory at ledger path simulates a non-NotFound read error: must return Err, not empty (#899).
    let bad_path = dir.path().join("as_dir");
    std::fs::create_dir_all(&bad_path).unwrap();
    assert!(Ledger::load(&bad_path).is_err());

    // Real file + held lock causes save failure; releasing lock lets next query retry and persist.
    dir.write(
        "projects/p1/s1.jsonl",
        asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10) + "\n",
    );
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append new message while holding the lock file so save fails.
    std::thread::sleep(std::time::Duration::from_millis(2));
    dir.write(
        "projects/p1/s1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    let lock_path = ledger_path.with_extension("json.lock");
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let held = opts.open(&lock_path).unwrap();
    // Capture fails while lock is held.
    assert!(ul
        .capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_13 + 10) * 1000
        )
        .is_err());
    // Query sees 2 requests in memory but marks dirty because save failed.
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13 + 20,
    );
    assert_eq!(
        Ledger::load(&ledger_path).unwrap().files["s1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        1
    );
    // Release lock; next query with unchanged file retries save and persists 2 requests.
    drop(held);
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13 + 30,
    );
    assert_eq!(
        Ledger::load(&ledger_path).unwrap().files["s1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        2
    );
}

#[test]
fn audit_7_capture_session_writes_durably_before_deletion() {
    let dir = TestDir::new();
    let transcript = dir.write(
        "projects/p1/cap-1.jsonl",
        asst("2026-12-28T12:15:00Z", "m1", "claude-opus-5-6", 400, 40) + "\n",
    );
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let mut threads = ThreadsSnapshot::default();
    threads.threads.insert(
        "cap-1".into(),
        ThreadMetaInput {
            name: Some("Ephemeral".into()),
            provider: Some("claude".into()),
            is_wsl: false,
        },
    );
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    assert!(ul
        .capture_session("cap-1", &ProviderQuotaReadings::default(), &threads, HOUR_13 * 1000)
        .unwrap());
    // Immediately delete transcript; ledger on disk has both figures and name (#884).
    std::fs::remove_file(&transcript).unwrap();
    let persisted = Ledger::load(&ledger_path).unwrap();
    assert_eq!(
        persisted.files["cap-1"].buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests,
        1
    );
    assert_eq!(persisted.threads["cap-1"].name.as_deref(), Some("Ephemeral"));
}

#[test]
fn audit_8_gemini_resolves_model_beyond_200_gen_metadata_rows() {
    fn pb_varint(mut n: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (n & 0x7f) as u8;
            n >>= 7;
            if n != 0 {
                b |= 0x80;
            }
            out.push(b);
            if n == 0 {
                break;
            }
        }
    }
    fn pb_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
        pb_varint((u64::from(field) << 3) | 2, out);
        pb_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }
    fn pb_v(field: u32, val: u64, out: &mut Vec<u8>) {
        pb_varint(u64::from(field) << 3, out);
        pb_varint(val, out);
    }
    let gen_meta = |num: u64, name: &str| {
        let mut f4 = Vec::new();
        pb_v(1, num, &mut f4);
        let mut f1 = Vec::new();
        pb_bytes(4, &f4, &mut f1);
        pb_bytes(19, name.as_bytes(), &mut f1);
        let mut root = Vec::new();
        pb_bytes(1, &f1, &mut root);
        root
    };
    let mut f1 = Vec::new();
    pb_v(1, (HOUR_12 + 60) as u64, &mut f1);
    let mut f9 = Vec::new();
    pb_v(1, 777, &mut f9);
    pb_v(2, 100, &mut f9);
    pb_v(3, 50, &mut f9);
    let mut step = Vec::new();
    pb_bytes(1, &f1, &mut step);
    pb_bytes(9, &f9, &mut step);

    struct DeepReader {
        metas: Vec<Vec<u8>>,
        step: Vec<u8>,
    }
    impl GeminiDbReader for DeepReader {
        fn read_db(
            &self,
            _path: &Path,
            on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
            need_gen_meta: &mut dyn FnMut() -> bool,
            on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
        ) -> Result<(), GeminiDbError> {
            let _ = on_step(1, &self.step);
            if need_gen_meta() {
                for m in &self.metas {
                    if !on_gen_meta(m) {
                        break;
                    }
                }
            }
            Ok(())
        }
    }

    let mut metas = vec![gen_meta(1, "gemini-4-neon-high"); 204];
    metas.push(gen_meta(777, "gemini-4-carbon-high")); // row 205
    let reader = DeepReader { metas, step };
    let scan = scan_gemini_db(Path::new("deep.db"), &reader, HOUR_12, &[]).unwrap();
    assert!(scan.buckets[&(HOUR_12, HOUR_12)].contains_key("gemini-4-carbon-high"));
}

#[test]
fn audit_10_11_window_end_divides_hour_uncovered_gap_is_null_and_since_emitted() {
    let dir = TestDir::new();
    let end_1 = HOUR_12 + 900; // 12:15:00Z
    let start_2 = HOUR_12 + 2700; // 12:45:00Z
    let lines = [
        asst("2026-12-28T12:10:00Z", "m1", "gpt-6.2-sol", 100_000, 10_000),
        asst("2026-12-28T12:30:00Z", "m2", "gpt-6.2-sol", 100_000, 10_000),
        asst("2026-12-28T12:50:00Z", "m3", "gpt-6.2-sol", 100_000, 10_000),
    ]
    .join("\n")
        + "\n";
    let path = dir.write("projects/p1/s1.jsonl", lines);

    let readings = ProviderQuotaReadings {
        openai: vec![
            QuotaReading {
                at: (HOUR_12 + 300) as f64,
                used: 50.0,
                reset: end_1 as f64,
            },
            QuotaReading {
                at: (HOUR_12 + 3000) as f64,
                used: 10.0,
                reset: (start_2 + WEEKLY_WINDOW_SECS) as f64,
            },
        ],
        ..ProviderQuotaReadings::default()
    };
    let boundaries = readings.all_boundaries(HOUR_13);
    assert!(boundaries.contains(&end_1));
    assert!(boundaries.contains(&start_2));

    let scan = scan_claude_transcript(&path, HOUR_12, &boundaries, ScanMode::FullWithHistory).unwrap();
    assert_eq!(scan.buckets.len(), 3);

    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_13,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: HOUR_13 * 1000,
        ..FileLedger::default()
    };
    fl.apply_scan(HOUR_12, scan.buckets);
    ledger.files.insert("s1".into(), fl);

    let resp = build_usage_response(
        &ledger,
        24,
        false,
        &readings,
        &ThreadsSnapshot::default(),
        &BTreeSet::new(),
        HOUR_13,
    );
    let openai = provider(&resp, "openai");
    // Visible `resets` lists window starts only (start_2), not window ends (end_1) (#883).
    let resets: Vec<i64> = openai["resets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_i64)
        .collect();
    assert_eq!(resets, vec![start_2]);

    let cells = openai["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 3);
    // 12:10 cell: starts at hour itself -> no `since`, gets full 50% of window 1 (not diluted by 12:30).
    assert!(cells[0].get("since").is_none());
    assert!((cells[0]["percent"].as_f64().unwrap() - 50.0).abs() < 1e-6);
    // 12:30 cell: in uncovered gap [12:15, 12:45) -> since = 12:15, percent = null (#883, #886).
    assert_eq!(cells[1]["since"], end_1);
    assert!(cells[1]["percent"].is_null());
    // 12:50 cell: in window 2 -> since = 12:45, gets 10% (#886).
    assert_eq!(cells[2]["since"], start_2);
    assert!((cells[2]["percent"].as_f64().unwrap() - 10.0).abs() < 1e-6);
}

#[test]
fn failure_1_worker_backs_off_on_repeated_save_failure_and_stops_immediately() {
    let dir = TestDir::new();
    dir.write(
        "projects/p1/s1.jsonl",
        asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10) + "\n",
    );
    // Ledger path is a directory so every save fails.
    let bad_ledger = dir.path().join("profile").join(LEDGER_FILE);
    std::fs::create_dir_all(&bad_ledger).unwrap();

    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13))
    .with_retry_backoff(std::time::Duration::from_millis(80));
    ul.configure(LedgerConfig {
        ledger_file: bad_ledger,
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });

    std::thread::sleep(std::time::Duration::from_millis(210));
    let passes = ul.worker_passes();
    // With 80 ms backoff over 210 ms, only a handful of passes run (never a hot loop).
    assert!((1..=6).contains(&passes), "expected backed-off passes, got {passes}");
    ul.stop();
}

#[test]
fn failure_2_capture_errors_when_transcript_unreadable_but_succeeds_without_files() {
    let dir = TestDir::new();
    let transcript = dir.write(
        "projects/p1/locked-1.jsonl",
        asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10) + "\n",
    );
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // A conversation with no files at all still answers Ok(true).
    assert!(ul
        .capture_session(
            "no-files-session",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_13 + 5) * 1000
        )
        .unwrap());

    // Open the transcript without sharing so capture_session cannot read it and must return Err.
    std::thread::sleep(std::time::Duration::from_millis(2));
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let held = opts.open(&transcript).unwrap();
    let res = ul.capture_session(
        "locked-1",
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        (HOUR_13 + 10) * 1000,
    );
    assert!(res.is_err(), "capture_session must fail when transcript cannot be read");
    drop(held);

    // Once released, capture_session succeeds.
    assert!(ul
        .capture_session(
            "locked-1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            (HOUR_13 + 20) * 1000
        )
        .unwrap());
}

#[test]
fn failure_3_failed_save_followed_by_later_scan_preserves_earlier_unsaved_hours() {
    let dir = TestDir::new();
    // Initial state on disk: hour 10 half read (1 request).
    let m10a = asst("2026-12-28T10:10:00Z", "m10a", "claude-opus-5-6", 100, 10);
    let m10b = asst("2026-12-28T10:40:00Z", "m10b", "claude-opus-5-6", 200, 20);
    let m11 = asst("2026-12-28T11:10:00Z", "m11", "claude-opus-5-6", 300, 30);
    let m12a = asst("2026-12-28T12:10:00Z", "m12a", "claude-opus-5-6", 400, 40);
    let m12b = asst("2026-12-28T12:40:00Z", "m12b", "claude-opus-5-6", 500, 50);

    dir.write("projects/p1/s1.jsonl", format!("{m10a}\n"));
    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let ul = UsageLedger::new(
        Arc::new(NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(test_clock(HOUR_13));
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.path().to_path_buf(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);
    assert_eq!(
        Ledger::load(&ledger_path).unwrap().files["s1"].buckets[&HOUR_10.to_string()]["claude-opus-5-6"].requests,
        1
    );

    // Scan 1 covers hours 10..=12, but save fails (lock held).
    std::thread::sleep(std::time::Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{m10a}\n{m10b}\n{m11}\n{m12a}\n"));
    let lock_path = ledger_path.with_extension("json.lock");
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    let held = opts.open(&lock_path).unwrap();
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13,
    );
    // Disk still has only 1 request in hour 10.
    assert_eq!(
        Ledger::load(&ledger_path).unwrap().files["s1"].buckets[&HOUR_10.to_string()]["claude-opus-5-6"].requests,
        1
    );
    drop(held);

    // Scan 2 starts from last_hour = 12 (after appending m12b) and succeeds; unsaved hours 10 and 11 must reach disk.
    std::thread::sleep(std::time::Duration::from_millis(2));
    dir.write(
        "projects/p1/s1.jsonl",
        format!("{m10a}\n{m10b}\n{m11}\n{m12a}\n{m12b}\n"),
    );
    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13 + 60,
    );

    let disk = Ledger::load(&ledger_path).unwrap();
    let buckets = &disk.files["s1"].buckets;
    assert_eq!(buckets[&HOUR_10.to_string()]["claude-opus-5-6"].requests, 2);
    assert_eq!(buckets[&HOUR_11.to_string()]["claude-opus-5-6"].requests, 1);
    assert_eq!(buckets[&HOUR_12.to_string()]["claude-opus-5-6"].requests, 2);
}
