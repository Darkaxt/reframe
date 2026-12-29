//! Round-5 follow-up regression tests: thread name retention across first-file CAS conflicts and orphan-name cleanup (#880).

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::gemini::{GeminiDbError, GeminiDbReader};
use super::store::{Ledger, PendingDelta, ThreadRecord};
use super::{LedgerConfig, ProviderQuotaReadings, ThreadMetaInput, ThreadsSnapshot, UsageLedger, LEDGER_FILE};
use crate::overview::Home;

const HOUR_12: i64 = 1_798_459_200; // 2026-12-28T12:00:00Z
const HOUR_13: i64 = HOUR_12 + 3600;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reframe-r5n-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, body: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, body).unwrap();
        path
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct NoopGemini;
impl GeminiDbReader for NoopGemini {
    fn read_db(
        &self,
        _: &std::path::Path,
        _: &mut dyn FnMut(i64, &[u8]) -> bool,
        _: &mut dyn FnMut() -> bool,
        _: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<(), GeminiDbError> {
        Ok(())
    }
}

fn asst(ts: &str, id: &str, model: &str, inp: u64, out: u64) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"{ts}","message":{{"id":"{id}","model":"{model}","usage":{{"input_tokens":{inp},"output_tokens":{out}}}}}}}"#
    )
}

fn fixed_clock(ms: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(move || ms)
}

fn wait_ready(ul: &UsageLedger, now_sec: i64) {
    for _ in 0..80 {
        let v = ul.query_usage(
            24,
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            now_sec,
        );
        if !v["filling"].as_bool().unwrap_or(true) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("initial fill did not complete");
}

fn snap(sid: &str, name: &str, updated_ms: i64) -> ThreadsSnapshot {
    ThreadsSnapshot {
        threads: BTreeMap::from([(
            sid.into(),
            ThreadMetaInput {
                name: Some(name.into()),
                provider: Some("claude".into()),
                is_wsl: false,
            },
        )]),
        has_wsl: false,
        updated_ms: Some(updated_ms),
    }
}

fn query_claude_requests_and_name(ul: &UsageLedger, sid: &str, now_sec: i64) -> (u64, Option<String>) {
    let resp = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        now_sec,
    );
    let claude = resp["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "claude")
        .unwrap();
    let reqs: u64 = claude["cells"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["thread"] == sid)
        .map(|c| c["requests"].as_u64().unwrap_or(0))
        .sum();
    let name = claude["threads"]
        .get(sid)
        .and_then(|t| t.get("name"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    (reqs, name)
}

#[test]
fn round5_first_file_conflict_keeps_newer_name_both_merge_orders_when_file_deleted() {
    for newer_merges_first in [true, false] {
        let dir = TempDir::new(if newer_merges_first {
            "first-del-b-first"
        } else {
            "first-del-a-first"
        });
        let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
        let cfg = LedgerConfig {
            homes: vec![Home {
                provider: "claude".into(),
                home: dir.0.clone(),
            }],
            agy_home: None,
        };
        let ul = UsageLedger::new(
            ledger_path.clone(),
            Arc::new(NoopGemini),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(fixed_clock(HOUR_13 * 1000));
        ul.configure(cfg.clone());
        wait_ready(&ul, HOUR_13);

        // Create s1 AFTER initial fill (no other file backs s1 yet).
        let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
        let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
        let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

        let list_old = snap("s1", "Name A", (HOUR_13 + 10) * 1000);
        let list_new = snap("s1", "Name B", (HOUR_13 + 20) * 1000);

        let base = ul.lock().effective_ledger();
        let delta_a = ul.scan_all(&cfg, &base, &[], &list_old, HOUR_13 * 1000, HOUR_13, false);

        std::thread::sleep(Duration::from_millis(2));
        dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
        let (delta_b, read_err, _) = ul.scan_sessions(&cfg, &base, &["s1".to_owned()], &[], &list_new, HOUR_13 * 1000);
        assert!(read_err.is_none());

        {
            let mut state = ul.lock();
            if newer_merges_first {
                state.pending.merge_from(delta_b);
                state.pending.merge_from(delta_a);
            } else {
                state.pending.merge_from(delta_a);
                state.pending.merge_from(delta_b);
            }
        }
        // Delete s1 before committing: first commit skips conflicted file and prunes name, retry must save both.
        fs::remove_file(&tx).unwrap();
        ul.commit_delta(&cfg, PendingDelta::default(), &[], &list_old, HOUR_13)
            .unwrap();

        let disk = Ledger::load(&ledger_path).unwrap();
        assert_eq!(disk.threads["s1"].name.as_deref(), Some("Name B"));
        assert_eq!(
            query_claude_requests_and_name(&ul, "s1", HOUR_13),
            (2, Some("Name B".into()))
        );
        assert!(ul.lock().pending.is_empty());
        ul.stop();
    }
}

#[test]
fn round5_first_file_conflict_older_caller_resolving_live_file_keeps_newer_name_after_deletion() {
    let dir = TempDir::new("first-live-old-resolver");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let cfg = LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };
    let ul = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000));
    ul.configure(cfg.clone());
    wait_ready(&ul, HOUR_13);

    // Create s1 AFTER initial fill.
    let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
    let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

    let list_old = snap("s1", "Name A", (HOUR_13 + 10) * 1000);
    let list_new = snap("s1", "Name B", (HOUR_13 + 20) * 1000);

    let base = ul.lock().effective_ledger();
    let delta_a = ul.scan_all(&cfg, &base, &[], &list_old, HOUR_13 * 1000, HOUR_13, false);

    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
    let (delta_b, read_err, _) = ul.scan_sessions(&cfg, &base, &["s1".to_owned()], &[], &list_new, HOUR_13 * 1000);
    assert!(read_err.is_none());

    {
        let mut state = ul.lock();
        state.pending.merge_from(delta_b);
        state.pending.merge_from(delta_a);
    }

    // Caller holding the OLDER thread list (`list_old`) resolves the conflict while s1 is STILL LIVE on disk.
    // Its rescan produces Name A, which must NOT replace pending Name B.
    ul.commit_delta(&cfg, PendingDelta::default(), &[], &list_old, HOUR_13)
        .unwrap();
    fs::remove_file(&tx).unwrap();

    let disk = Ledger::load(&ledger_path).unwrap();
    assert_eq!(disk.threads["s1"].name.as_deref(), Some("Name B"));
    assert_eq!(
        query_claude_requests_and_name(&ul, "s1", HOUR_13),
        (2, Some("Name B".into()))
    );
    assert!(ul.lock().pending.is_empty());
    ul.stop();
}

#[test]
fn round5_orphan_pending_name_without_backing_file_is_dropped_and_does_not_loop() {
    let dir = TempDir::new("orphan-name");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let cfg = LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };
    let ul = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000));
    ul.configure(cfg.clone());
    wait_ready(&ul, HOUR_13);

    // Record a thread name for a session with neither a saved nor a pending file.
    let mut orphan = PendingDelta::default();
    orphan.record_thread(
        "no-file-session".into(),
        ThreadRecord {
            name: Some("Orphan".into()),
            provider: Some("claude".into()),
            updated_at_ms: (HOUR_13 + 10) * 1000,
        },
    );
    ul.commit_delta(&cfg, orphan, &[], &ThreadsSnapshot::default(), HOUR_13)
        .unwrap();
    assert!(
        ul.lock().pending.is_empty(),
        "pending name without any backing file must be dropped so worker does not retry forever"
    );
    let disk = Ledger::load(&ledger_path).unwrap();
    assert!(!disk.threads.contains_key("no-file-session"));
    ul.stop();
}
