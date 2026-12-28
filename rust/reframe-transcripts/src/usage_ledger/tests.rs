//! Tests for the quota usage ledger, readers, pricing and window estimation (U1–U10).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::overview::Home;
use crate::testdir::TestDir;

use super::claude::{list_claude_files, scan_claude_transcript};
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
    gen_metas: Vec<Vec<u8>>,
    /// Descending by idx.
    steps: Vec<(i64, Vec<u8>)>,
    busy: bool,
    steps_seen: Mutex<Vec<i64>>,
}

impl GeminiDbReader for MockGeminiReader {
    fn read_db(
        &self,
        _path: &Path,
        on_gen_meta: &mut dyn FnMut(&[u8]),
        on_step: &mut dyn FnMut(i64, &[u8]) -> bool,
    ) -> Result<(), GeminiDbError> {
        if self.busy {
            return Err(GeminiDbError::Busy);
        }
        for m in &self.gen_metas {
            on_gen_meta(m);
        }
        for (idx, blob) in &self.steps {
            self.steps_seen.lock().unwrap().push(*idx);
            if !on_step(*idx, blob) {
                break;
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
    let scan = scan_claude_transcript(&path, HOUR_12, &[]).unwrap();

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
    let ul = UsageLedger::new(
        Arc::new(super::gemini::NullGeminiDbReader),
        Arc::new(ThreadsSnapshot::default),
        || {},
    );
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
        gen_metas: vec![encode_gen_meta(42, "gemini-4-neon-high")],
        steps: vec![
            (3, encode_step(HOUR_13 + 100, Some((42, 500, 120, 300)))),
            (2, encode_step(HOUR_13 + 50, None)), // no field 9 -> not a request
            (1, encode_step(HOUR_12 + 50, Some((42, 999, 999, 999)))), // before cutoff -> stops
            (0, encode_step(HOUR_12 + 10, Some((42, 111, 111, 111)))), // never visited
        ],
        busy: false,
        steps_seen: Mutex::new(Vec::new()),
    };
    let scan = scan_gemini_db(Path::new("fake.db"), &reader, HOUR_13, &[]).unwrap();
    assert_eq!(*reader.steps_seen.lock().unwrap(), vec![3, 2, 1]);
    let b = &scan.buckets[&(HOUR_13, HOUR_13)]["gemini-4-neon-high"];
    assert_eq!(b.requests, 1);
    assert_eq!(b.input, 500);
    assert_eq!(b.output, 120);
    assert_eq!(b.cached, 300);

    let busy_reader = MockGeminiReader {
        gen_metas: vec![],
        steps: vec![],
        busy: true,
        steps_seen: Mutex::new(Vec::new()),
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

    let scan = scan_claude_transcript(&transcript, HOUR_12, &[]).unwrap();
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
        updated_at: HOUR_13,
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
    ledger.files.insert("p/gone-thread.jsonl".into(), fl);
    ledger.threads.insert(
        "gone-thread".into(),
        super::store::ThreadRecord {
            name: Some("Refactor worker".into()),
            provider: Some("claude".into()),
        },
    );

    // Thread is no longer in threads.json.
    let resp = build_usage_response(
        &ledger,
        24,
        false,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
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
    let fresh = Ledger::load(&file);
    assert!(!fresh.initial_fill_complete);
    assert!(fresh.files.is_empty());

    // Writer A writes file A (plus an old 40-day hour that must be pruned).
    let old_hour = HOUR_12 - RETENTION_SECS - 86_400;
    update_ledger(&file, HOUR_13, |l| {
        let mut a = FileLedger {
            provider_hint: "claude".into(),
            session_id: "sa".into(),
            updated_at: HOUR_13,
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
        l.files.insert("a.jsonl".into(), a);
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
        updated_at: HOUR_13 + 10,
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
    b_ledger.files.insert("b.jsonl".into(), b);

    let merged = update_ledger(&file, HOUR_13 + 10, |disk| disk.merge_from(&b_ledger)).unwrap();
    assert!(merged.files.contains_key("a.jsonl"));
    assert!(merged.files.contains_key("b.jsonl"));
    assert!(!merged.files["a.jsonl"].buckets.contains_key(&old_hour.to_string()));
    assert!(merged.files["a.jsonl"].buckets.contains_key(&HOUR_12.to_string()));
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

    let scan = scan_claude_transcript(&path, HOUR_12, &pw.resets).unwrap();
    assert_eq!(scan.buckets.len(), 2);

    let mut ledger = Ledger {
        initial_fill_complete: true,
        updated_at: HOUR_14,
        ..Ledger::default()
    };
    let mut fl = FileLedger {
        provider_hint: "openai".into(),
        session_id: "s1".into(),
        updated_at: HOUR_14,
        ..FileLedger::default()
    };
    fl.apply_scan(HOUR_12, scan.buckets);
    ledger.files.insert("s1.jsonl".into(), fl);

    let resp = build_usage_response(&ledger, 24, false, &readings, &ThreadsSnapshot::default(), HOUR_14);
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
    let scan = scan_claude_transcript(&path, HOUR_12, &[]).unwrap();
    let ledger_path = dir.path().join(LEDGER_FILE);
    update_ledger(&ledger_path, HOUR_13, |l| {
        let mut fl = FileLedger {
            provider_hint: "claude".into(),
            session_id: "s1".into(),
            updated_at: HOUR_13,
            ..FileLedger::default()
        };
        fl.apply_scan(HOUR_12, scan.buckets);
        l.files.insert("s1.jsonl".into(), fl);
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
    assert!((neon.output - 15.0).abs() < 1e-9);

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
        updated_at: HOUR_13,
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
    ledger.files.insert("s1.jsonl".into(), fl);

    let readings_zero = ProviderQuotaReadings {
        openai: vec![QuotaReading {
            at: HOUR_13 as f64,
            used: 0.0,
            reset: (HOUR_12 + WEEKLY_WINDOW_SECS) as f64,
        }],
        ..ProviderQuotaReadings::default()
    };
    let resp0 = build_usage_response(&ledger, 24, false, &readings_zero, &ThreadsSnapshot::default(), HOUR_13);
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
    let resp1 = build_usage_response(&ledger, 24, false, &readings_one, &ThreadsSnapshot::default(), HOUR_13);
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
        updated_at: HOUR_13,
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
    ledger.files.insert("s1.jsonl".into(), fl);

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

    let resp = build_usage_response(&ledger, 24, false, &ProviderQuotaReadings::default(), &threads, HOUR_13);
    assert_eq!(resp["missing"], json!(["wsl"]));
    let claude = provider(&resp, "claude");
    assert!(claude["window"].is_null());
    assert!(claude["cells"][0]["percent"].is_null());
    assert_eq!(claude["cells"][0]["written"], 500);
    assert!(claude["cells"][0]["units"].as_f64().unwrap() > 0.0);
    assert_eq!(claude["threads"]["s1"]["gone"], false);
}
