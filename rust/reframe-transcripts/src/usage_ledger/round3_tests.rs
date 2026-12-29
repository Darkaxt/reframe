//! Round-5 audit regression tests: CAS per-file revision (#880), list-stamped thread names (#880),
//! and profile-bound ledger across configure (#899).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::gemini::{GeminiDbError, GeminiDbReader};
use super::store::{update_ledger_delta, Ledger, PendingDelta};
use super::{LedgerConfig, ProviderQuotaReadings, ThreadMetaInput, ThreadsSnapshot, UsageLedger, LEDGER_FILE};
use crate::overview::Home;

const HOUR_12: i64 = 1_798_459_200; // 2026-12-28T12:00:00Z
const HOUR_13: i64 = HOUR_12 + 3600;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reframe-r5-{tag}-{}-{}",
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

fn lock_exclusive(path: &std::path::Path) -> File {
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0);
    }
    opts.open(path).unwrap()
}

fn wait_ready(ul: &UsageLedger, now_sec: i64) {
    for _ in 0..120 {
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

fn session_reqs_and_input(ledger_path: &std::path::Path, key: &str, hour: i64) -> (u64, u64) {
    let disk = Ledger::load(ledger_path).unwrap();
    let b = disk
        .files
        .get(key)
        .and_then(|f| f.buckets.get(&hour.to_string()))
        .and_then(|m| m.get("claude-opus-5-6"));
    b.map_or((0, 0), |b| (b.requests, b.input))
}

#[test]
fn round5_880_200_files_advancing_clock_vs_earlier_clock_capture_both_orders() {
    for b_commits_first in [true, false] {
        let dir = TempDir::new(if b_commits_first {
            "880-200-b-first"
        } else {
            "880-200-a-first"
        });
        let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
        for i in 0..200 {
            dir.write(
                &format!("projects/p1/s-{i:03}.jsonl"),
                format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
            );
        }

        let cfg = LedgerConfig {
            homes: vec![Home {
                provider: "claude".into(),
                home: dir.0.clone(),
            }],
            agy_home: None,
        };

        // Host A has an advancing clock ahead of Host B's clock.
        let tick_a = Arc::new(AtomicI64::new((HOUR_13 + 100) * 1000));
        let clock_a = {
            let t = Arc::clone(&tick_a);
            Arc::new(move || t.fetch_add(500, Ordering::Relaxed))
        };
        let ul_a = UsageLedger::new(
            ledger_path.clone(),
            Arc::new(NoopGemini),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(clock_a);
        ul_a.configure(cfg.clone());
        wait_ready(&ul_a, HOUR_13 + 100);

        let ul_b = UsageLedger::new(
            ledger_path.clone(),
            Arc::new(NoopGemini),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(fixed_clock((HOUR_13 + 10) * 1000));
        ul_b.configure(cfg.clone());
        wait_ready(&ul_b, HOUR_13 + 10);

        // Append a 2nd request to the 200th file (s-199).
        std::thread::sleep(Duration::from_millis(2));
        let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
        let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
        if b_commits_first {
            // Host A scans 200 files while s-199 has 1 request (fresh mtime so a_delta includes s-199), then B
            // appends + captures s-199 at an EARLIER clock and commits first; A's commit hits CAS conflict, re-scans
            // s-199 against B's disk entry -> 2 requests stay.
            dir.write("projects/p1/s-199.jsonl", format!("{line1}\n"));
            let base_a = Ledger::load(&ledger_path).unwrap();
            let a_delta = ul_a.scan_all(
                &cfg,
                &base_a,
                &[],
                &ThreadsSnapshot::default(),
                (HOUR_13 + 500) * 1000,
                HOUR_13 + 500,
                false,
            );
            assert!(a_delta.files.contains_key("s-199"));

            std::thread::sleep(Duration::from_millis(2));
            dir.write("projects/p1/s-199.jsonl", format!("{line1}\n{line2}\n"));
            assert!(ul_b
                .capture_session(
                    "s-199",
                    &ProviderQuotaReadings::default(),
                    &ThreadsSnapshot::default(),
                    (HOUR_13 + 10) * 1000,
                )
                .unwrap());
            assert_eq!(session_reqs_and_input(&ledger_path, "s-199", HOUR_12), (2, 300));

            ul_a.commit_delta(&cfg, a_delta, &[], &ThreadsSnapshot::default(), HOUR_13 + 500)
                .unwrap();
        } else {
            // Reverse commit order: A modifies/commits s-199 with 1 request (after touching mtime) at a LATER clock,
            // while B started from the earlier revision before A committed, then B captures s-199 with 2 requests at
            // an EARLIER clock -> B hits CAS conflict, re-scans from A's disk entry, writes 2 requests, only then
            // returns saved: true.
            let base_b = Ledger::load(&ledger_path).unwrap();
            dir.write("projects/p1/s-199.jsonl", format!("{line1}\n"));
            let _ = ul_a.query_usage(
                24,
                &ProviderQuotaReadings::default(),
                &ThreadsSnapshot::default(),
                HOUR_13 + 500,
            );
            assert_eq!(session_reqs_and_input(&ledger_path, "s-199", HOUR_12), (1, 100));

            std::thread::sleep(Duration::from_millis(2));
            dir.write("projects/p1/s-199.jsonl", format!("{line1}\n{line2}\n"));
            let (b_delta, read_err, _) = ul_b.scan_sessions(
                &cfg,
                &base_b,
                &["s-199".to_owned()],
                &[],
                &ThreadsSnapshot::default(),
                (HOUR_13 + 10) * 1000,
            );
            assert!(read_err.is_none());
            // B's delta carries base_revision from before A's commit, so first CAS attempt conflicts and re-scans.
            ul_b.commit_delta(&cfg, b_delta, &[], &ThreadsSnapshot::default(), HOUR_13 + 10)
                .unwrap();
        }

        assert_eq!(session_reqs_and_input(&ledger_path, "s-199", HOUR_12), (2, 300));
        ul_a.stop();
        ul_b.stop();
    }
}

#[test]
fn round5_880_earlier_scan_commits_after_capture_file_present_and_deleted() {
    for delete_file in [false, true] {
        let dir = TempDir::new(if delete_file { "880-gone" } else { "880-present" });
        let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
        let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
        let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
        let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

        let cfg = LedgerConfig {
            homes: vec![Home {
                provider: "claude".into(),
                home: dir.0.clone(),
            }],
            agy_home: None,
        };
        let ul_a = UsageLedger::new(
            ledger_path.clone(),
            Arc::new(NoopGemini),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(fixed_clock((HOUR_13 + 900) * 1000));
        ul_a.configure(cfg.clone());
        wait_ready(&ul_a, HOUR_13 + 900);

        let ul_b = UsageLedger::new(
            ledger_path.clone(),
            Arc::new(NoopGemini),
            Arc::new(ThreadsSnapshot::default),
            Arc::new(ProviderQuotaReadings::default),
            || {},
        )
        .with_clock(fixed_clock((HOUR_13 + 5) * 1000));
        ul_b.configure(cfg.clone());
        wait_ready(&ul_b, HOUR_13 + 5);

        // A scans s1 with 1 request (touch mtime so A produces a delta).
        std::thread::sleep(Duration::from_millis(2));
        dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));
        let base_a = Ledger::load(&ledger_path).unwrap();
        let a_delta = ul_a.scan_all(
            &cfg,
            &base_a,
            &[],
            &ThreadsSnapshot::default(),
            (HOUR_13 + 900) * 1000,
            HOUR_13 + 900,
            false,
        );
        assert!(a_delta.files.contains_key("s1"));

        // B appends 2nd request and captures s1, committing BEFORE A.
        std::thread::sleep(Duration::from_millis(2));
        dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
        assert!(ul_b
            .capture_session(
                "s1",
                &ProviderQuotaReadings::default(),
                &ThreadsSnapshot::default(),
                (HOUR_13 + 5) * 1000,
            )
            .unwrap());
        if delete_file {
            fs::remove_file(&tx).unwrap();
        }

        // Now A commits its earlier 1-request scan (with a much later clock): B's 2 requests must stay.
        ul_a.commit_delta(&cfg, a_delta, &[], &ThreadsSnapshot::default(), HOUR_13 + 900)
            .unwrap();
        assert_eq!(session_reqs_and_input(&ledger_path, "s1", HOUR_12), (2, 300));

        ul_a.stop();
        ul_b.stop();
    }
}

#[test]
fn round5_880_pending_after_failed_write_file_deleted_no_other_writer() {
    let dir = TempDir::new("880-pending-deleted");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
    let line3 = asst("2026-12-28T12:30:00Z", "m3", "claude-opus-5-6", 300, 30);
    let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

    let ul = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_retry_backoff(Duration::from_millis(30))
    .with_clock(fixed_clock(HOUR_13 * 1000));
    ul.configure(LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Two failed writes in a row while locked (merging pending keeps the FIRST base_revision), then delete file.
    let held = lock_exclusive(&ledger_path.with_extension("json.lock"));
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
    assert!(ul
        .capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 1000,
        )
        .is_err());
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n{line3}\n"));
    assert!(ul
        .capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 2000,
        )
        .is_err());

    fs::remove_file(&tx).unwrap();
    drop(held);

    let mut persisted = false;
    for _ in 0..40 {
        if session_reqs_and_input(&ledger_path, "s1", HOUR_12) == (3, 600) {
            persisted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    ul.stop();
    assert!(persisted, "merged pending delta for deleted file must persist on retry");
}

#[test]
fn round5_880_older_thread_list_does_not_overwrite_newer_name_even_after_deletion() {
    let dir = TempDir::new("880-names");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let tx = dir.write(
        "projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    dir.write(
        "projects/p1/s2.jsonl",
        format!("{}\n", asst("2026-12-28T12:12:00Z", "m2", "claude-opus-5-6", 50, 5)),
    );
    let cfg = LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };

    let ul_a = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock((HOUR_13 + 500) * 1000));
    ul_a.configure(cfg.clone());
    wait_ready(&ul_a, HOUR_13 + 500);

    let ul_b = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock((HOUR_13 + 10) * 1000));
    ul_b.configure(cfg.clone());
    wait_ready(&ul_b, HOUR_13 + 10);

    let snap_with = |sid: &str, name: &str, updated_ms: Option<i64>| ThreadsSnapshot {
        threads: BTreeMap::from([(
            sid.into(),
            ThreadMetaInput {
                name: Some(name.into()),
                provider: Some("claude".into()),
                is_wsl: false,
            },
        )]),
        has_wsl: false,
        updated_ms,
    };

    // Pass A reads threads.json with "Name A" (list updated at T1), even though A's scan clock is much later.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    let list_a = snap_with("s1", "Name A", Some((HOUR_13 + 10) * 1000));
    let base_a = Ledger::load(&ledger_path).unwrap();
    let a_delta = ul_a.scan_all(
        &cfg,
        &base_a,
        &[],
        &list_a,
        (HOUR_13 + 500) * 1000,
        HOUR_13 + 500,
        false,
    );
    assert_eq!(a_delta.threads["s1"].name.as_deref(), Some("Name A"));

    // Capture B reads newer threads.json with "Name B" (list updated at T2 > T1) and commits FIRST.
    let list_b = snap_with("s1", "Name B", Some((HOUR_13 + 20) * 1000));
    assert!(ul_b
        .capture_session("s1", &ProviderQuotaReadings::default(), &list_b, (HOUR_13 + 10) * 1000)
        .unwrap());
    fs::remove_file(&tx).unwrap();

    // Pass A commits AFTER B: "Name B" must stay!
    ul_a.commit_delta(&cfg, a_delta, &[], &list_a, HOUR_13 + 500).unwrap();
    let disk = Ledger::load(&ledger_path).unwrap();
    assert_eq!(disk.threads["s1"].name.as_deref(), Some("Name B"));

    // A snapshot with no readable `updated` timestamp (`None`) must NOT overwrite "Name B".
    let list_no_ts = snap_with("s1", "Unstamped", None);
    let _ = ul_a.query_usage(24, &ProviderQuotaReadings::default(), &list_no_ts, HOUR_13 + 600);
    let disk2 = Ledger::load(&ledger_path).unwrap();
    assert_eq!(disk2.threads["s1"].name.as_deref(), Some("Name B"));

    // Verify `updated_ms = None` still fills a missing name on an existing session (s2).
    let mut fill_delta = PendingDelta::default();
    fill_delta.record_thread(
        "s2".into(),
        super::store::ThreadRecord {
            name: Some("Filled".into()),
            provider: Some("claude".into()),
            updated_at_ms: 0,
        },
    );
    let out = update_ledger_delta(&ledger_path, HOUR_13 + 600, &fill_delta, &disk2).unwrap();
    assert_eq!(out.disk.threads["s2"].name.as_deref(), Some("Filled"));

    ul_a.stop();
    ul_b.stop();
}

#[test]
fn round5_899_reconfigure_preserves_pending_when_locked_and_file_gone() {
    let dir = TempDir::new("899-reconfigure");
    let home1 = dir.0.join("home1");
    let home2 = dir.0.join("home2");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    fs::create_dir_all(&home1).unwrap();
    fs::create_dir_all(&home2).unwrap();

    let tx1 = dir.write(
        "home1/projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    dir.write(
        "home2/projects/p2/s2.jsonl",
        format!("{}\n", asst("2026-12-28T12:15:00Z", "m2", "claude-opus-5-6", 250, 25)),
    );

    let ul = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_retry_backoff(Duration::from_millis(30))
    .with_clock(fixed_clock(HOUR_13 * 1000));

    ul.configure(LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: home1.clone(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append to s1, lock record, capture fails, delete s1, reconfigure with another home, release lock.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "home1/projects/p1/s1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m1b", "claude-opus-5-6", 150, 15),
        ),
    );
    let held = lock_exclusive(&ledger_path.with_extension("json.lock"));
    assert!(ul
        .capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 1000,
        )
        .is_err());
    fs::remove_file(&tx1).unwrap();

    ul.configure(LedgerConfig {
        homes: vec![
            Home {
                provider: "claude".into(),
                home: home1,
            },
            Home {
                provider: "claude".into(),
                home: home2,
            },
        ],
        agy_home: None,
    });
    drop(held);

    let mut arrived = false;
    for _ in 0..40 {
        if session_reqs_and_input(&ledger_path, "s1", HOUR_12) == (2, 250) {
            arrived = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(arrived, "pending usage for deleted s1 must survive configure");

    let _ = ul.query_usage(
        24,
        &ProviderQuotaReadings::default(),
        &ThreadsSnapshot::default(),
        HOUR_13,
    );
    assert_eq!(session_reqs_and_input(&ledger_path, "s2", HOUR_12), (1, 250));
    ul.stop();
}

#[test]
fn round5_point1_in_host_older_pass_does_not_overwrite_newer_capture_in_pending() {
    for capture_merges_first in [true, false] {
        let dir = TempDir::new(if capture_merges_first {
            "p1-c-first"
        } else {
            "p1-y-first"
        });
        let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
        let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
        let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
        let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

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

        // Pass Y scans s1 with 1 request (fresh mtime) from saved base (base_pending_seq = 0).
        std::thread::sleep(Duration::from_millis(2));
        dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));
        let base_y = ul.lock().effective_ledger();
        let delta_y = ul.scan_all(
            &cfg,
            &base_y,
            &[],
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000,
            HOUR_13,
            false,
        );
        assert!(delta_y.files.contains_key("s1"));

        // Second request appended; Capture C scans s1 with 2 requests from the same saved base (base_pending_seq = 0).
        std::thread::sleep(Duration::from_millis(2));
        dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
        let base_c = ul.lock().effective_ledger();
        let (delta_c, read_err, _) = ul.scan_sessions(
            &cfg,
            &base_c,
            &["s1".to_owned()],
            &[],
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000,
        );
        assert!(read_err.is_none());

        // Merge both into pending before commit in either order, then delete the transcript before commit.
        {
            let mut state = ul.lock();
            if capture_merges_first {
                state.pending.merge_from(delta_c);
                state.pending.merge_from(delta_y);
            } else {
                state.pending.merge_from(delta_y);
                state.pending.merge_from(delta_c);
            }
            assert!(
                state.pending.files["s1"].needs_rescan,
                "unrelated in-host merge must flag needs_rescan"
            );
        }
        fs::remove_file(&tx).unwrap();

        ul.commit_delta(&cfg, PendingDelta::default(), &[], &ThreadsSnapshot::default(), HOUR_13)
            .unwrap();
        assert_eq!(session_reqs_and_input(&ledger_path, "s1", HOUR_12), (2, 300));
        ul.stop();
    }
}

#[test]
fn round5_point2_resolver_does_not_drop_newer_capture_merged_during_rescan() {
    let dir = TempDir::new("p2-resolver-race");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
    let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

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

    // Put a stale 1-request reading in pending and snapshot `flushed` (representing a conflicted flush attempt).
    let disk_before = Ledger::load(&ledger_path).unwrap();
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));
    let base1 = ul.lock().effective_ledger();
    let delta1 = ul.scan_all(
        &cfg,
        &base1,
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13 * 1000,
        HOUR_13,
        false,
    );
    let flushed = {
        let mut state = ul.lock();
        state.pending.merge_from(delta1);
        state.pending.clone()
    };

    // Meanwhile Capture C reads 2 requests and merges into pending (bumping `seq`), then the transcript is deleted.
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
    let (delta_c, read_err, _) = ul.scan_sessions(
        &cfg,
        &base1,
        &["s1".to_owned()],
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13 * 1000,
    );
    assert!(read_err.is_none());
    {
        let mut state = ul.lock();
        state.pending.merge_from(delta_c);
    }

    // Resolver finishes for the older `flushed` seq: because `cur.seq != flushed.seq`, it MUST NOT drop or overwrite C.
    ul.resolve_conflicts(
        &cfg,
        &disk_before,
        &["s1".to_owned()],
        &flushed,
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13,
    )
    .unwrap();
    assert!(
        ul.lock().pending.files.contains_key("s1"),
        "resolver must not drop newer pending entry merged during rescan"
    );

    fs::remove_file(&tx).unwrap();
    ul.commit_delta(&cfg, PendingDelta::default(), &[], &ThreadsSnapshot::default(), HOUR_13)
        .unwrap();
    assert_eq!(session_reqs_and_input(&ledger_path, "s1", HOUR_12), (2, 300));
    ul.stop();
}

#[test]
fn round5_point3_file_vanished_after_listing_is_gone_not_unchanged() {
    use super::claude::ClaudeFile;
    use super::refresh::refresh_claude_file;
    use super::FileRefresh;

    let dir = TempDir::new("p3-vanished");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
    let tx = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

    // Simulate a file listed before deletion, then deleted before File::open inside refresh_claude_file.
    let listed = ClaudeFile {
        key: "s1".into(),
        provider_hint: "claude".into(),
        session_id: "s1".into(),
        path: tx.clone(),
        is_subagent: false,
    };
    fs::remove_file(&tx).unwrap();
    let mut delta = PendingDelta::default();
    let res = refresh_claude_file(
        &Ledger::default(),
        &mut delta,
        &listed,
        HOUR_12,
        &[],
        &ThreadsSnapshot::default(),
        |_| (0, 0),
        HOUR_13 * 1000,
    );
    assert!(
        matches!(res, FileRefresh::Gone),
        "NotFound on open must return FileRefresh::Gone, not Unchanged"
    );

    // End-to-end: pending 2-request reading whose file is gone when resolve_conflicts runs settles by file state.
    let tx2 = dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));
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

    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));
    let base = ul.lock().effective_ledger();
    let (delta2, err, _) = ul.scan_sessions(
        &cfg,
        &base,
        &["s1".to_owned()],
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13 * 1000,
    );
    assert!(err.is_none());
    let flushed = {
        let mut state = ul.lock();
        state.pending.merge_from(delta2);
        state.pending.clone()
    };
    fs::remove_file(&tx2).unwrap();

    let disk = Ledger::load(&ledger_path).unwrap();
    ul.resolve_conflicts(
        &cfg,
        &disk,
        &["s1".to_owned()],
        &flushed,
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13,
    )
    .unwrap();
    assert!(ul.lock().pending.files["s1"].force_if_later_state);
    ul.commit_delta(&cfg, PendingDelta::default(), &[], &ThreadsSnapshot::default(), HOUR_13)
        .unwrap();
    assert_eq!(session_reqs_and_input(&ledger_path, "s1", HOUR_12), (2, 300));
    ul.stop();
}

#[test]
fn round5_point4_rebuilt_ledger_gets_distinct_non_repeating_revision() {
    let dir = TempDir::new("p4-rebuilt-rev");
    let ledger_path = dir.0.join("profile").join(LEDGER_FILE);
    let line1 = asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10);
    let line2 = asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20);
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));

    let cfg = LedgerConfig {
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };
    let ul_a = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000));
    ul_a.configure(cfg.clone());
    wait_ready(&ul_a, HOUR_13);

    let rev1 = Ledger::load(&ledger_path).unwrap().files["s1"].revision;
    assert_ne!(rev1, 0);

    // Host A scans s1 (1 request, fresh mtime) with base_revision = Some(rev1).
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n"));
    let base_a = Ledger::load(&ledger_path).unwrap();
    let delta_a = ul_a.scan_all(
        &cfg,
        &base_a,
        &[],
        &ThreadsSnapshot::default(),
        HOUR_13 * 1000,
        HOUR_13,
        false,
    );
    assert_eq!(delta_a.files["s1"].base_revision, Some(rev1));

    // Ledger is damaged and begun again by Host B after a 2nd request is appended.
    fs::write(&ledger_path, b"{corrupt").unwrap();
    std::thread::sleep(Duration::from_millis(2));
    dir.write("projects/p1/s1.jsonl", format!("{line1}\n{line2}\n"));

    let ul_b = UsageLedger::new(
        ledger_path.clone(),
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000));
    ul_b.configure(cfg.clone());
    wait_ready(&ul_b, HOUR_13);

    let rev2 = Ledger::load(&ledger_path).unwrap().files["s1"].revision;
    assert_ne!(rev2, 0);
    assert_ne!(rev1, rev2, "rebuilt ledger must not reuse the previous revision");

    // Host A commits its older 1-request delta with base_revision = Some(rev1): CAS must conflict and keep 2 requests.
    ul_a.commit_delta(&cfg, delta_a, &[], &ThreadsSnapshot::default(), HOUR_13)
        .unwrap();
    assert_eq!(session_reqs_and_input(&ledger_path, "s1", HOUR_12), (2, 300));

    ul_a.stop();
    ul_b.stop();
}
