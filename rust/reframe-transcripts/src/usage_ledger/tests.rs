//! Tests for the quota usage ledger, readers, pricing and window estimation (U1–U10).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::overview::Home;
use crate::testdir::TestDir;

use super::claude::{list_claude_files, scan_claude_transcript, ScanMode};
use super::gemini::{scan_gemini_db, GeminiDbError, GeminiDbReader};
use super::pricing::{cost_units, rates_for};
use super::store::{update_ledger, Bucket, FileLedger, Ledger, RETENTION_SECS};
use super::windows::{build_windows, QuotaReading, WEEKLY_WINDOW_SECS};
use super::{
    build_usage_response, LedgerConfig, ProviderQuotaReadings, ThreadMetaInput, ThreadsSnapshot, UsageLedger,
    LEDGER_FILE,
};

// 2026-12-28T12:00:00Z
const HOUR_12: i64 = 1_798_459_200;
const HOUR_13: i64 = HOUR_12 + 3600;
const HOUR_14: i64 = HOUR_12 + 7200;

#[allow(clippy::too_many_arguments)]
fn assistant_line(ts: &str, id: &str, model: &str, input: u64, cached: u64, w5: u64, w1: u64, output: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": ts,
        "message": {
            "id": id,
            "model": model,
            "usage": {
                "input_tokens": input,
                "cache_read_input_tokens": cached,
                "cache_creation_input_tokens": w5 + w1,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": w5,
                    "ephemeral_1h_input_tokens": w1
                },
                "output_tokens": output
            }
        }
    })
    .to_string()
}

fn provider<'a>(resp: &'a Value, id: &str) -> &'a Value {
    resp["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

// Protobuf encoding helpers for synthetic Gemini .db tests (U3).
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

fn pb_field_varint(field: u32, val: u64, out: &mut Vec<u8>) {
    pb_varint(u64::from(field) << 3, out);
    pb_varint(val, out);
}

fn pb_field_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
    pb_varint((u64::from(field) << 3) | 2, out);
    pb_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn encode_gen_meta(model_num: u64, model_name: &str) -> Vec<u8> {
    let mut f4 = Vec::new();
    pb_field_varint(1, model_num, &mut f4);
    let mut f1 = Vec::new();
    pb_field_bytes(4, &f4, &mut f1);
    pb_field_bytes(19, model_name.as_bytes(), &mut f1);
    let mut root = Vec::new();
    pb_field_bytes(1, &f1, &mut root);
    root
}

fn encode_step(ts_sec: i64, usage: Option<(u64, u64, u64, u64)>) -> Vec<u8> {
    let mut f1 = Vec::new();
    pb_field_varint(1, ts_sec as u64, &mut f1);
    let mut root = Vec::new();
    pb_field_bytes(1, &f1, &mut root);
    if let Some((model_num, input, output, cached)) = usage {
        let mut f9 = Vec::new();
        pb_field_varint(1, model_num, &mut f9);
        pb_field_varint(2, input, &mut f9);
        pb_field_varint(3, output, &mut f9);
        pb_field_varint(5, cached, &mut f9);
        pb_field_bytes(9, &f9, &mut root);
    }
    root
}

struct MockGeminiReader {
    /// Descending by idx.
    gen_metas: Vec<Vec<u8>>,
    /// Descending by idx.
    steps: Vec<(i64, Vec<u8>)>,
    busy: bool,
    steps_seen: Mutex<Vec<i64>>,
    gen_metas_seen: Mutex<usize>,
}

impl GeminiDbReader for MockGeminiReader {
    fn read_db(
        &self,
        _path: &Path,
        on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
        need_gen_meta: &mut dyn FnMut() -> bool,
        on_gen_meta: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), GeminiDbError> {
        if self.busy {
            return Err(GeminiDbError::Busy);
        }
        for (idx, blob) in &self.steps {
            self.steps_seen.lock().unwrap().push(*idx);
            if !on_step(*idx, blob) {
                break;
            }
        }
        if need_gen_meta() {
            for m in &self.gen_metas {
                *self.gen_metas_seen.lock().unwrap() += 1;
                if !on_gen_meta(m) {
                    break;
                }
            }
        }
        Ok(())
    }
}

#[test]
fn u1_multiline_message_counts_once_with_largest_output_in_first_line_hour() {
    let dir = TestDir::new();
    // Message starts at 12:59:55Z and finishes at 13:00:05Z with growing output_tokens.
    let lines = [
        assistant_line("2026-12-28T12:59:55Z", "msg-1", "claude-opus-5-6", 100, 500, 50, 20, 10),
        assistant_line("2026-12-28T13:00:01Z", "msg-1", "claude-opus-5-6", 100, 500, 50, 20, 80),
        assistant_line(
            "2026-12-28T13:00:05Z",
            "msg-1",
            "claude-opus-5-6",
            100,
            500,
            50,
            20,
            250,
        ),
    ]
    .join("\n")
        + "\n";
    let path = dir.write("projects/p1/s1.jsonl", lines);
    let scan = scan_claude_transcript(&path, HOUR_12, &[], ScanMode::FullWithHistory).unwrap();

    assert_eq!(scan.buckets.len(), 1);
    let b = &scan.buckets[&(HOUR_12, HOUR_12)]["claude-opus-5-6"];
    assert_eq!(b.requests, 1);
    assert_eq!(b.input, 100);
    assert_eq!(b.cached, 500);
    assert_eq!(b.write_5m, 50);
    assert_eq!(b.write_1h, 20);
    assert_eq!(b.output, 250);
}

#[test]
fn u2_subagents_counted_for_parent_thread_and_synthetic_model_excluded() {
    let dir = TestDir::new();
    let main_lines = [
        assistant_line("2026-12-28T12:10:00Z", "m1", "gpt-6.2-sol", 1000, 200, 0, 0, 300),
        assistant_line("2026-12-28T12:11:00Z", "m2", "<synthetic>", 999, 0, 0, 0, 999),
    ]
    .join("\n")
        + "\n";
    let sub_lines = assistant_line("2026-12-28T12:15:00Z", "s1", "gpt-6-luna", 400, 100, 0, 0, 50) + "\n";

    dir.write("projects/p1/thread-a.jsonl", main_lines);
    dir.write("projects/p1/thread-a/subagents/helper/agent-1.jsonl", sub_lines);

    let homes = vec![Home {
        provider: "claude".into(),
        home: dir.path().to_path_buf(),
    }];
    let files = list_claude_files(&homes);
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.session_id == "thread-a"));
    assert_eq!(files.iter().filter(|f| f.is_subagent).count(), 1);

    let ledger_path = dir.path().join("profile").join(LEDGER_FILE);
    let tick = Arc::new(std::sync::atomic::AtomicI64::new(HOUR_13 * 1000));
    let clock = {
        let t = tick.clone();
        Arc::new(move || t.fetch_add(10, std::sync::atomic::Ordering::Relaxed))
    };
    let ul = UsageLedger::new(
        Arc::new(super::gemini::NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(clock);
    ul.configure(LedgerConfig {
        ledger_file: ledger_path,
        homes,
        agy_home: None,
    });
    // Wait for initial fill to finish.
    let mut resp = Value::Null;
    for _ in 0..100 {
        resp = ul.query_usage(
            24,
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13,
        );
        if resp["filling"] == false {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(resp["filling"], false);
    let openai = provider(&resp, "openai");
    let cells = openai["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert!(cells.iter().all(|c| c["thread"] == "thread-a"));
    assert!(cells.iter().any(|c| c["model"] == "gpt-6.2-sol" && c["requests"] == 1));
    assert!(cells.iter().any(|c| c["model"] == "gpt-6-luna" && c["requests"] == 1));
    assert!(!cells.iter().any(|c| c["model"] == "<synthetic>"));
}

#[test]
fn u3_gemini_protobuf_decodes_steps_stops_early_and_handles_busy() {
    let reader = MockGeminiReader {
        gen_metas: vec![
            encode_gen_meta(42, "gemini-4-neon-high"),
            encode_gen_meta(99, "gemini-4-carbon-high"), // must not be read once 42 is resolved
        ],
        steps: vec![
            (3, encode_step(HOUR_13 + 100, Some((42, 500, 120, 300)))),
            (2, encode_step(HOUR_13 + 50, None)), // no field 9 -> not a request
            (1, encode_step(HOUR_12 + 50, Some((42, 999, 999, 999)))), // before cutoff -> stops
            (0, encode_step(HOUR_12 + 10, Some((42, 111, 111, 111)))), // never visited
        ],
        busy: false,
        steps_seen: Mutex::new(Vec::new()),
        gen_metas_seen: Mutex::new(0),
    };
    let scan = scan_gemini_db(Path::new("fake.db"), &reader, HOUR_13, &[]).unwrap();
    assert_eq!(*reader.steps_seen.lock().unwrap(), vec![3, 2, 1]);
    // Stopped after resolving model 42 from the first gen_metadata row.
    assert_eq!(*reader.gen_metas_seen.lock().unwrap(), 1);
    let b = &scan.buckets[&(HOUR_13, HOUR_13)]["gemini-4-neon-high"];
    assert_eq!(b.requests, 1);
    assert_eq!(b.input, 500);
    assert_eq!(b.output, 120);
    assert_eq!(b.cached, 300);

    // No steps after cutoff: gen_metadata is never read at all.
    let no_new_steps = MockGeminiReader {
        gen_metas: vec![encode_gen_meta(42, "gemini-4-neon-high")],
        steps: vec![(1, encode_step(HOUR_12 + 50, Some((42, 10, 10, 0))))],
        busy: false,
        steps_seen: Mutex::new(Vec::new()),
        gen_metas_seen: Mutex::new(0),
    };
    let empty_scan = scan_gemini_db(Path::new("fake.db"), &no_new_steps, HOUR_13, &[]).unwrap();
    assert!(empty_scan.buckets.is_empty());
    assert_eq!(*no_new_steps.gen_metas_seen.lock().unwrap(), 0);

    let busy_reader = MockGeminiReader {
        gen_metas: vec![],
        steps: vec![],
        busy: true,
        steps_seen: Mutex::new(Vec::new()),
        gen_metas_seen: Mutex::new(0),
    };
    assert_eq!(
        scan_gemini_db(Path::new("fake.db"), &busy_reader, HOUR_13, &[]).unwrap_err(),
        GeminiDbError::Busy
    );
}

#[test]
fn u4_compaction_move_to_history_never_duplicates_or_loses_messages() {
    let dir = TestDir::new();
    let msg_a = assistant_line("2026-12-28T12:10:00Z", "msg-a", "claude-sonnet-5-6", 100, 0, 0, 0, 40);
    let msg_b = assistant_line("2026-12-28T12:20:00Z", "msg-b", "claude-sonnet-5-6", 200, 0, 0, 0, 60);
    let msg_c = assistant_line("2026-12-28T13:05:00Z", "msg-c", "claude-sonnet-5-6", 300, 0, 0, 0, 90);

    // Simulate compaction where msg-b appears in BOTH history.jsonl and the main transcript, while msg-a moved to history.
    let transcript = dir.write("projects/p1/s1.jsonl", format!("{msg_b}\n{msg_c}\n"));
    dir.write("projects/p1/s1/history/history.jsonl", format!("{msg_a}\n{msg_b}\n"));

    let scan = scan_claude_transcript(&transcript, HOUR_12, &[], ScanMode::FullWithHistory).unwrap();
    let h12 = &scan.buckets[&(HOUR_12, HOUR_12)]["claude-sonnet-5-6"];
    assert_eq!(h12.requests, 2);
    assert_eq!(h12.input, 300);
    assert_eq!(h12.output, 100);
    let h13 = &scan.buckets[&(HOUR_13, HOUR_13)]["claude-sonnet-5-6"];
    assert_eq!(h13.requests, 1);
    assert_eq!(h13.input, 300);
}

#[test]
fn u5_deleted_thread_keeps_its_figures_and_name() {
    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_13,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "claude".into(),
        session_id: "gone-thread".into(),
        last_hour: Some(HOUR_12),
        updated_at_ms: HOUR_13 * 1000,
        ..FileLedger::default()
    };
    fl.buckets.insert(
        HOUR_12.to_string(),
        BTreeMap::from([(
            "claude-opus-5-6".into(),
            Bucket {
                requests: 3,
                input: 1000,
                cached: 200,
                write_5m: 0,
                write_1h: 0,
                output: 500,
            },
        )]),
    );
    ledger.files.insert("gone-thread".into(), fl);
    ledger.threads.insert(
        "gone-thread".into(),
        super::store::ThreadRecord {
            name: Some("Refactor worker".into()),
            provider: Some("claude".into()),
            updated_at_ms: HOUR_13 * 1000,
        },
    );

    // Thread is no longer in threads.json and has no live file.
    let resp = build_usage_response(
        &ledger,
        24,
        false,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        &BTreeSet::new(),
        HOUR_13,
    );
    let claude = provider(&resp, "claude");
    assert_eq!(claude["threads"]["gone-thread"]["name"], "Refactor worker");
    assert_eq!(claude["threads"]["gone-thread"]["sessionId"], "gone-thread");
    assert_eq!(claude["threads"]["gone-thread"]["gone"], true);
    assert_eq!(claude["cells"].as_array().unwrap().len(), 1);
}

#[test]
fn u6_damaged_file_recovers_retention_prunes_35_days_and_two_writers_merge() {
    let dir = TestDir::new();
    let file = dir.path().join(LEDGER_FILE);
    std::fs::write(&file, b"{corrupt json").unwrap();
    // Damaged file starts fresh, not an error.
    let fresh = Ledger::load(&file).unwrap();
    assert!(!fresh.initial_fill_complete);
    assert!(fresh.files.is_empty());

    // Writer A writes file A (plus an old 40-day hour that must be pruned).
    let old_hour = HOUR_12 - RETENTION_SECS - 86_400;
    update_ledger(&file, HOUR_13, |l| {
        let mut a = FileLedger {
            provider_hint: "claude".into(),
            session_id: "sa".into(),
            updated_at_ms: HOUR_13 * 1000,
            ..FileLedger::default()
        };
        a.buckets.insert(
            old_hour.to_string(),
            BTreeMap::from([(
                "claude-opus-5-6".into(),
                Bucket {
                    requests: 1,
                    input: 10,
                    ..Bucket::default()
                },
            )]),
        );
        a.buckets.insert(
            HOUR_12.to_string(),
            BTreeMap::from([(
                "claude-opus-5-6".into(),
                Bucket {
                    requests: 2,
                    input: 20,
                    ..Bucket::default()
                },
            )]),
        );
        l.files.insert("sa".into(), a);
    })
    .unwrap();

    // Writer B writes file B concurrently (via merge_from): file A survives, old_hour was pruned.
    let mut b_ledger = Ledger {
        updated_at: HOUR_13 + 10,
        ..Ledger::default()
    };
    let mut b = FileLedger {
        provider_hint: "openai".into(),
        session_id: "sb".into(),
        updated_at_ms: (HOUR_13 + 10) * 1000,
        ..FileLedger::default()
    };
    b.buckets.insert(
        HOUR_12.to_string(),
        BTreeMap::from([(
            "gpt-6.2-sol".into(),
            Bucket {
                requests: 1,
                input: 50,
                ..Bucket::default()
            },
        )]),
    );
    b_ledger.files.insert("sb".into(), b);

    let merged = update_ledger(&file, HOUR_13 + 10, |disk| disk.merge_from(&b_ledger)).unwrap();
    assert!(merged.files.contains_key("sa"));
    assert!(merged.files.contains_key("sb"));
    assert!(!merged.files["sa"].buckets.contains_key(&old_hour.to_string()));
    assert!(merged.files["sa"].buckets.contains_key(&HOUR_12.to_string()));
}

#[test]
fn u7_reset_inside_hour_splits_cells_and_percentages_between_windows() {
    let dir = TestDir::new();
    let reset_at = HOUR_13 + 1800; // 13:30:00Z, inside HOUR_13
    let lines = [
        assistant_line(
            "2026-12-28T13:10:00Z",
            "before",
            "gpt-6.2-sol",
            100_000,
            0,
            0,
            0,
            10_000,
        ),
        assistant_line("2026-12-28T13:40:00Z", "after", "gpt-6.2-sol", 100_000, 0, 0, 0, 10_000),
    ]
    .join("\n")
        + "\n";
    let path = dir.write("projects/p1/s1.jsonl", lines);

    // Early reset at 13:30:00Z: used fell from 80% to 5%.
    let readings = ProviderQuotaReadings {
        openai: vec![
            QuotaReading {
                at: (HOUR_13 + 600) as f64,
                used: 80.0,
                reset: (HOUR_13 + WEEKLY_WINDOW_SECS) as f64,
            },
            QuotaReading {
                at: reset_at as f64,
                used: 5.0,
                reset: (reset_at + WEEKLY_WINDOW_SECS) as f64,
            },
        ],
        ..ProviderQuotaReadings::default()
    };
    let pw = build_windows(&readings.openai, WEEKLY_WINDOW_SECS, HOUR_14);
    assert!(pw.resets.contains(&reset_at));

    let scan = scan_claude_transcript(&path, HOUR_12, &pw.boundaries, ScanMode::FullWithHistory).unwrap();
    assert_eq!(scan.buckets.len(), 2);

    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_14,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: HOUR_14 * 1000,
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
        HOUR_14,
    );
    let openai = provider(&resp, "openai");
    let cells = openai["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 2);
    assert_eq!(cells[0]["hour"], HOUR_13);
    assert_eq!(cells[1]["hour"], HOUR_13);
    assert!((cells[0]["percent"].as_f64().unwrap() - 80.0).abs() < 1e-6);
    assert!((cells[1]["percent"].as_f64().unwrap() - 5.0).abs() < 1e-6);
    assert!(openai["resets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r.as_i64() == Some(reset_at)));
}

#[test]
fn u8_ledger_stores_no_prompt_text_or_account_identity() {
    let dir = TestDir::new();
    let secret_prompt = "TOP_SECRET_USER_PROMPT_TEXT";
    let lines = format!(
        "{}\n{}\n",
        json!({ "type": "user", "timestamp": "2026-12-28T12:05:00Z", "message": { "content": secret_prompt } }),
        assistant_line("2026-12-28T12:06:00Z", "m1", "claude-opus-5-6", 50, 0, 0, 0, 20)
    );
    let path = dir.write("projects/p1/s1.jsonl", lines);
    let scan = scan_claude_transcript(&path, HOUR_12, &[], ScanMode::FullWithHistory).unwrap();
    let ledger_path = dir.path().join(LEDGER_FILE);
    update_ledger(&ledger_path, HOUR_13, |l| {
        let mut fl = FileLedger {
            provider_hint: "claude".into(),
            session_id: "s1".into(),
            updated_at_ms: HOUR_13 * 1000,
            ..FileLedger::default()
        };
        fl.apply_scan(HOUR_12, scan.buckets);
        l.files.insert("s1".into(), fl);
    })
    .unwrap();
    let raw = std::fs::read_to_string(&ledger_path).unwrap();
    assert!(!raw.contains(secret_prompt));
}

#[test]
fn u9_pricing_weights_unknown_models_and_small_used_percent() {
    let (astra, known_a) = rates_for("openai", "gpt-6.3-astra");
    let (astra_fast, known_af) = rates_for("openai", "gpt-6.3-astra-fast");
    assert!(known_a && known_af);
    assert!((astra_fast.input - astra.input * 2.0).abs() < 1e-9);

    let (sol, _) = rates_for("openai", "gpt-6.2-sol");
    let (unk, known_u) = rates_for("openai", "gpt-6.9-mystery");
    assert!(!known_u);
    assert_eq!(unk, sol);

    let (neon, known_n) = rates_for("gemini", "gemini-4-neon-xhigh");
    assert!(known_n);
    assert!((neon.cached - 0.15).abs() < 1e-9);
    assert!((neon.output - 15.0).abs() < 1e-9);
    assert!(!rates_for("gemini", "gemini-4-argon").1);
    assert!((rates_for("openai", "gpt-6-astra").0.input - 10.0).abs() < 1e-9);
    assert!(!rates_for("openai", "gpt-6-terra").1);
    assert!(!rates_for("openai", "gpt-6.1-luna").1);
    assert!((rates_for("claude", "claude-opus-4-6-20260205").0.input - 5.0).abs() < 1e-9);
    assert!((rates_for("claude", "claude-haiku-4-5").0.input - 1.0).abs() < 1e-9);
    assert!(!rates_for("claude", "claude-opus-4-1").1);

    let (opus, _) = rates_for("claude", "claude-opus-5-6[1m]");
    assert!((cost_units(&opus, 1_000_000, 0, 0, 0, 0) - 4.0).abs() < 1e-9);
    assert!((cost_units(&opus, 0, 0, 1_000_000, 0, 0) - 5.0).abs() < 1e-9);
    assert!((cost_units(&opus, 0, 0, 0, 1_000_000, 0) - 8.0).abs() < 1e-9);

    // Unknown model is reported in `unknownModels`; 0% and 1% windows produce sane percentages.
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
    fl.buckets.insert(
        HOUR_12.to_string(),
        BTreeMap::from([(
            "gpt-6.9-mystery".into(),
            Bucket {
                requests: 1,
                input: 1000,
                output: 500,
                ..Bucket::default()
            },
        )]),
    );
    ledger.files.insert("s1".into(), fl);

    let readings_zero = ProviderQuotaReadings {
        openai: vec![QuotaReading {
            at: HOUR_13 as f64,
            used: 0.0,
            reset: (HOUR_12 + WEEKLY_WINDOW_SECS) as f64,
        }],
        ..ProviderQuotaReadings::default()
    };
    let resp0 = build_usage_response(
        &ledger,
        24,
        false,
        &readings_zero,
        &ThreadsSnapshot::default(),
        &BTreeSet::new(),
        HOUR_13,
    );
    let o0 = provider(&resp0, "openai");
    assert_eq!(o0["unknownModels"], json!(["gpt-6.9-mystery"]));
    assert_eq!(o0["cells"][0]["percent"], 0.0);

    let readings_one = ProviderQuotaReadings {
        openai: vec![QuotaReading {
            at: HOUR_13 as f64,
            used: 1.0,
            reset: (HOUR_12 + WEEKLY_WINDOW_SECS) as f64,
        }],
        ..ProviderQuotaReadings::default()
    };
    let resp1 = build_usage_response(
        &ledger,
        24,
        false,
        &readings_one,
        &ThreadsSnapshot::default(),
        &BTreeSet::new(),
        HOUR_13,
    );
    let pct1 = provider(&resp1, "openai")["cells"][0]["percent"].as_f64().unwrap();
    assert!((pct1 - 1.0).abs() < 1e-6);
}

#[test]
fn u10_without_quota_reading_window_and_percent_are_null_and_wsl_missing_reported() {
    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_13,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "claude".into(),
        session_id: "s1".into(),
        updated_at_ms: HOUR_13 * 1000,
        ..FileLedger::default()
    };
    fl.buckets.insert(
        HOUR_12.to_string(),
        BTreeMap::from([(
            "claude-opus-5-6".into(),
            Bucket {
                requests: 2,
                input: 5000,
                cached: 1000,
                write_5m: 200,
                write_1h: 300,
                output: 800,
            },
        )]),
    );
    ledger.files.insert("s1".into(), fl);

    let mut threads = ThreadsSnapshot {
        threads: BTreeMap::new(),
        has_wsl: true,
    };
    threads.threads.insert(
        "s1".into(),
        ThreadMetaInput {
            name: Some("Main".into()),
            provider: Some("claude".into()),
            is_wsl: false,
        },
    );

    let resp = build_usage_response(
        &ledger,
        24,
        false,
        &ProviderQuotaReadings::default(),
        &threads,
        &BTreeSet::new(),
        HOUR_13,
    );
    assert_eq!(resp["missing"], json!(["wsl"]));
    let claude = provider(&resp, "claude");
    assert!(claude["window"].is_null());
    assert!(claude["cells"][0]["percent"].is_null());
    assert_eq!(claude["cells"][0]["written"], 500);
    assert!(claude["cells"][0]["units"].as_f64().unwrap() > 0.0);
    assert_eq!(claude["threads"]["s1"]["gone"], false);
}

#[test]
fn merge_from_replaces_whole_hours_without_doubling_split_reset_slices() {
    let reset_at = HOUR_13 + 1800;
    let bucket = |req: u64| {
        BTreeMap::from([(
            "gpt-6.2-sol".into(),
            Bucket {
                requests: req,
                input: req * 100,
                ..Bucket::default()
            },
        )])
    };

    // Disk has split hour ("h" and "h:r"); newer incoming scan from cutoff HOUR_13 has only "h".
    let mut disk = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 100) * 1000,
        scanned_from: Some(HOUR_13),
        ..FileLedger::default()
    };
    disk.buckets.insert(HOUR_12.to_string(), bucket(1));
    disk.buckets.insert(HOUR_13.to_string(), bucket(2));
    disk.buckets.insert(format!("{HOUR_13}:{reset_at}"), bucket(3));

    let mut newer = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 200) * 1000,
        scanned_from: Some(HOUR_13),
        ..FileLedger::default()
    };
    newer.buckets.insert(HOUR_13.to_string(), bucket(5));

    disk.merge_from(&newer);
    assert_eq!(disk.buckets.len(), 2); // HOUR_12 preserved, HOUR_13 replaced, stale "HOUR_13:reset_at" removed
    assert_eq!(disk.buckets[&HOUR_12.to_string()]["gpt-6.2-sol"].requests, 1);
    assert_eq!(disk.buckets[&HOUR_13.to_string()]["gpt-6.2-sol"].requests, 5);
    assert!(!disk.buckets.contains_key(&format!("{HOUR_13}:{reset_at}")));

    // Reverse direction: disk is newer with split ("h" and "h:r"), older incoming has unsplit "h" and older HOUR_12.
    let mut newer_split = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 300) * 1000,
        scanned_from: Some(HOUR_13),
        ..FileLedger::default()
    };
    newer_split.buckets.insert(HOUR_13.to_string(), bucket(2));
    newer_split.buckets.insert(format!("{HOUR_13}:{reset_at}"), bucket(3));

    let mut older_unsplit = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 200) * 1000,
        scanned_from: Some(HOUR_12),
        ..FileLedger::default()
    };
    older_unsplit.buckets.insert(HOUR_12.to_string(), bucket(4));
    older_unsplit.buckets.insert(HOUR_13.to_string(), bucket(99));

    newer_split.merge_from(&older_unsplit);
    assert_eq!(newer_split.buckets[&HOUR_12.to_string()]["gpt-6.2-sol"].requests, 4);
    assert_eq!(newer_split.buckets[&HOUR_13.to_string()]["gpt-6.2-sol"].requests, 2);
    assert_eq!(
        newer_split.buckets[&format!("{HOUR_13}:{reset_at}")]["gpt-6.2-sol"].requests,
        3
    );

    // Incoming newer with scanned_from = HOUR_13 must not mix a split slice "h12:r" into disk's existing "h12".
    let reset_12 = HOUR_12 + 1800;
    let mut disk_old = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 100) * 1000,
        scanned_from: Some(HOUR_12),
        ..FileLedger::default()
    };
    disk_old.buckets.insert(HOUR_12.to_string(), bucket(7));

    let mut incoming_newer = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at_ms: (HOUR_13 + 400) * 1000,
        scanned_from: Some(HOUR_13),
        ..FileLedger::default()
    };
    incoming_newer.buckets.insert(HOUR_12.to_string(), bucket(3));
    incoming_newer
        .buckets
        .insert(format!("{HOUR_12}:{reset_12}"), bucket(4));
    incoming_newer.buckets.insert(HOUR_13.to_string(), bucket(1));

    disk_old.merge_from(&incoming_newer);
    assert_eq!(disk_old.buckets[&HOUR_12.to_string()]["gpt-6.2-sol"].requests, 7);
    assert!(!disk_old.buckets.contains_key(&format!("{HOUR_12}:{reset_12}")));
    assert_eq!(disk_old.buckets[&HOUR_13.to_string()]["gpt-6.2-sol"].requests, 1);
}

#[test]
fn false_resets_ignored_and_real_reset_at_same_time_detected() {
    let reset = (HOUR_13 + WEEKLY_WINDOW_SECS) as f64;
    // Idle threads repeating 40, 41, 40, 41, 42 must stay one window with highest reading 42.
    let noisy: Vec<QuotaReading> = [40.0, 41.0, 40.0, 41.0, 42.0]
        .iter()
        .enumerate()
        .map(|(i, &used)| QuotaReading {
            at: (HOUR_12 + (i as i64) * 60) as f64,
            used,
            reset,
        })
        .collect();
    let pw = build_windows(&noisy, WEEKLY_WINDOW_SECS, HOUR_13);
    assert_eq!(pw.segments.len(), 1);
    assert_eq!(pw.segments[0].used, 42.0);

    // 60 then 0 at the same reset time is a real early reset; an earlier-window reading is passed over.
    let mut with_reset = noisy;
    with_reset.push(QuotaReading {
        at: (HOUR_12 + 400) as f64,
        used: 90.0,
        reset: reset - 7200.0, // earlier window -> passed over
    });
    with_reset.push(QuotaReading {
        at: (HOUR_12 + 500) as f64,
        used: 60.0,
        reset,
    });
    with_reset.push(QuotaReading {
        at: (HOUR_12 + 600) as f64,
        used: 0.0,
        reset,
    });
    let pw2 = build_windows(&with_reset, WEEKLY_WINDOW_SECS, HOUR_13);
    assert_eq!(pw2.segments.len(), 2);
    assert_eq!(pw2.segments[0].used, 60.0);
    assert_eq!(pw2.segments[1].used, 0.0);
    assert_eq!(pw2.segments[1].start, HOUR_12 + 600);

    // Unused (0%) window whose reset rolls forward by 1+ hours across 5 readings, then 3% used: one window, one reset.
    let mut rolling: Vec<QuotaReading> = (0..5)
        .map(|i| QuotaReading {
            at: (HOUR_12 + i * 7200) as f64,
            used: 0.0,
            reset: (HOUR_12 + WEEKLY_WINDOW_SECS + i * 7200) as f64,
        })
        .collect();
    rolling.push(QuotaReading {
        at: (HOUR_12 + 5 * 7200) as f64,
        used: 3.0,
        reset: (HOUR_12 + WEEKLY_WINDOW_SECS + 5 * 7200) as f64,
    });
    let pw3 = build_windows(&rolling, WEEKLY_WINDOW_SECS, HOUR_12 + 5 * 7200 + 60);
    assert_eq!(pw3.segments.len(), 1);
    assert_eq!(pw3.resets.len(), 1);
    assert_eq!(pw3.segments[0].used, 3.0);
    assert_eq!(pw3.segments[0].start, HOUR_12 + 5 * 7200);
    assert_eq!(pw3.resets[0], HOUR_12 + 5 * 7200);
}

#[test]
fn external_thread_with_existing_transcript_is_not_gone() {
    let dir = TestDir::new();
    let main_path = dir.write(
        "projects/p1/ext-thread.jsonl",
        assistant_line("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 0, 0, 0, 50) + "\n",
    );
    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_13,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "claude".into(),
        session_id: "ext-thread".into(),
        is_subagent: false,
        updated_at_ms: HOUR_13 * 1000,
        ..FileLedger::default()
    };
    fl.buckets.insert(
        HOUR_12.to_string(),
        BTreeMap::from([(
            "claude-opus-5-6".into(),
            Bucket {
                requests: 1,
                input: 100,
                output: 50,
                ..Bucket::default()
            },
        )]),
    );
    ledger.files.insert("ext-thread".into(), fl);
    let _ = main_path;

    // Not in threads.json, but main transcript exists on disk (in live_main) -> gone is false.
    let live_main = BTreeSet::from(["ext-thread".to_owned()]);
    let resp = build_usage_response(
        &ledger,
        24,
        false,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        &live_main,
        HOUR_13,
    );
    assert_eq!(provider(&resp, "claude")["threads"]["ext-thread"]["gone"], false);

    // Once the transcript is deleted (absent from live_main) -> gone becomes true.
    let resp_after = build_usage_response(
        &ledger,
        24,
        false,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        &BTreeSet::new(),
        HOUR_13,
    );
    assert_eq!(provider(&resp_after, "claude")["threads"]["ext-thread"]["gone"], true);
}

#[test]
fn unreadable_history_returns_error_instead_of_truncating() {
    let dir = TestDir::new();
    let transcript = dir.write(
        "projects/p1/s1.jsonl",
        assistant_line("2026-12-28T13:05:00Z", "m1", "claude-opus-5-6", 100, 0, 0, 0, 50) + "\n",
    );
    // A directory at history/history.jsonl exists (not NotFound) and cannot be opened as a file.
    std::fs::create_dir_all(dir.path().join("projects/p1/s1/history/history.jsonl")).unwrap();
    assert!(scan_claude_transcript(&transcript, HOUR_12, &[], ScanMode::FullWithHistory).is_err());
}
