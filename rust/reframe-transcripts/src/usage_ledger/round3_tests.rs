//! Round-3 audit regression tests (#880, #899).

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use super::gemini::{GeminiDbError, GeminiDbReader};
use super::store::{Bucket, FileLedger, Ledger, PendingDelta};
use super::{LedgerConfig, ProviderQuotaReadings, ThreadsSnapshot, UsageLedger};
use crate::overview::Home;

const HOUR_12: i64 = 1_798_459_200; // 2026-12-28T12:00:00Z
const HOUR_13: i64 = HOUR_12 + 3600;

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reframe-r3-{tag}-{}-{}",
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
fn round3_880_late_file_read_keeps_both_requests() {
    let dir = TempDir::new("880-late-read");
    let ledger_path = dir.0.join("quota-usage.json");
    let tx = dir.write(
        "projects/p1/race-1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    let cfg = LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };

    // Host A starts with a clock that will pause on its capture read once armed.
    let a_time = Arc::new(AtomicI64::new(HOUR_13 * 1000));
    let arm_pause = Arc::new(AtomicBool::new(false));
    let at_barrier = Arc::new(Barrier::new(2));
    let resume_barrier = Arc::new(Barrier::new(2));

    let clock_a = {
        let a_time = Arc::clone(&a_time);
        let arm_pause = Arc::clone(&arm_pause);
        let at_barrier = Arc::clone(&at_barrier);
        let resume_barrier = Arc::clone(&resume_barrier);
        Arc::new(move || {
            if arm_pause.swap(false, Ordering::SeqCst) {
                at_barrier.wait();
                resume_barrier.wait();
            }
            a_time.load(Ordering::SeqCst)
        })
    };

    let ul_a = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(clock_a);
    ul_a.configure(cfg.clone());
    wait_ready(&ul_a, HOUR_13);

    let ul_b = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000 + 5_000));
    ul_b.configure(cfg);
    wait_ready(&ul_b, HOUR_13);

    // Arm A's pause right before its file read, then start A's capture.
    arm_pause.store(true, Ordering::SeqCst);
    let ul_a_bg = ul_a.clone();
    let ta = std::thread::spawn(move || {
        ul_a_bg.capture_session(
            "race-1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000,
        )
    });
    // Wait until A is parked immediately before its file read.
    at_barrier.wait();

    // B captures the 1-request transcript and commits at T + 5000.
    assert!(ul_b
        .capture_session(
            "race-1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 5_000,
        )
        .unwrap());

    // A second request is appended, clock advances to T + 10000, and A resumes its file read.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/race-1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    a_time.store(HOUR_13 * 1000 + 10_000, Ordering::SeqCst);
    resume_barrier.wait();
    assert!(ta.join().unwrap().unwrap());

    // Delete the transcript; both requests must be present on disk.
    fs::remove_file(&tx).unwrap();
    assert_eq!(session_reqs_and_input(&ledger_path, "race-1", HOUR_12), (2, 300));

    ul_a.stop();
    ul_b.stop();
}

#[test]
fn round3_880_reverse_completion_order_keeps_both_requests() {
    let dir = TempDir::new("880-reverse");
    let ledger_path = dir.0.join("quota-usage.json");
    let tx = dir.write(
        "projects/p1/race-2.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    let cfg = LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: dir.0.clone(),
        }],
        agy_home: None,
    };

    let ul_b = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_retry_backoff(Duration::from_millis(30))
    .with_clock(fixed_clock(HOUR_13 * 1000 + 5_000));
    ul_b.configure(cfg.clone());
    wait_ready(&ul_b, HOUR_13);

    let ul_a = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(fixed_clock(HOUR_13 * 1000 + 10_000));
    ul_a.configure(cfg);
    wait_ready(&ul_a, HOUR_13);

    // Update transcript to 1 request (fresh mtime) and hold disk lock so B reads at T + 5000 but cannot commit yet.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/race-2.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    let held = lock_exclusive(&ledger_path.with_extension("json.lock"));
    assert!(ul_b
        .capture_session(
            "race-2",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 5_000,
        )
        .is_err());

    // Append second request, release lock, and let A read at T + 10000 and commit FIRST.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/race-2.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    drop(held);
    assert!(ul_a
        .capture_session(
            "race-2",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 10_000,
        )
        .unwrap());

    // Delete the transcript, then let B's worker retry flushing its earlier T + 5000 reading AFTER A committed.
    fs::remove_file(&tx).unwrap();
    let before = ul_b.worker_passes();
    for _ in 0..40 {
        if ul_b.worker_passes() > before {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(session_reqs_and_input(&ledger_path, "race-2", HOUR_12), (2, 300));

    ul_a.stop();
    ul_b.stop();
}

#[test]
fn round3_880_equal_timestamp_larger_size_wins() {
    let make = |ts: i64, size: u64, reqs: u64| {
        let mut f = FileLedger {
            session_id: "s1".into(),
            size,
            updated_at_ms: ts,
            scanned_from: Some(HOUR_12),
            ..FileLedger::default()
        };
        let mut models = std::collections::BTreeMap::new();
        models.insert(
            "m".into(),
            Bucket {
                requests: reqs,
                ..Bucket::default()
            },
        );
        f.buckets.insert(HOUR_12.to_string(), models);
        f
    };

    // apply_delta: larger size wins on exact timestamp tie; smaller or equal keeps existing.
    let mut disk = make(1000, 100, 1);
    disk.apply_delta(&make(1000, 200, 2));
    assert_eq!(disk.size, 200);
    assert_eq!(disk.buckets[&HOUR_12.to_string()]["m"].requests, 2);

    disk.apply_delta(&make(1000, 150, 1));
    assert_eq!(disk.size, 200);
    assert_eq!(disk.buckets[&HOUR_12.to_string()]["m"].requests, 2);

    disk.apply_delta(&make(1000, 200, 9));
    assert_eq!(disk.buckets[&HOUR_12.to_string()]["m"].requests, 2);

    // merge_pending & remove_flushed follow the same tie rule.
    let mut pending = PendingDelta::default();
    pending.record_file("s1".into(), make(1000, 100, 1));
    let flushed = pending.clone();
    pending.record_file("s1".into(), make(1000, 200, 2));
    pending.remove_flushed(&flushed);
    assert!(
        pending.files.contains_key("s1"),
        "larger same-ts entry must stay pending"
    );
    assert_eq!(pending.files["s1"].size, 200);
}

#[test]
fn round3_899_configure_same_ledger_file_preserves_pending_across_home_change() {
    let dir = TempDir::new("899-same-file");
    let home1 = dir.0.join("home1");
    let home2 = dir.0.join("home2");
    let ledger_path = dir.0.join("quota-usage.json");
    fs::create_dir_all(&home1).unwrap();
    fs::create_dir_all(&home2).unwrap();

    let tx1 = dir.write(
        "home1/projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );
    let tx2 = dir.write(
        "home2/projects/p2/s2.jsonl",
        format!("{}\n", asst("2026-12-28T12:15:00Z", "m2", "claude-opus-5-6", 250, 25)),
    );
    assert!(tx2.is_file());

    let ul = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_retry_backoff(Duration::from_millis(30))
    .with_clock(fixed_clock(HOUR_13 * 1000));

    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
        homes: vec![Home {
            provider: "claude".into(),
            home: home1.clone(),
        }],
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append to s1, hold disk lock so capture fails, delete s1, then reconfigure with an added home.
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

    // Reconfigure with the SAME ledger_file and one additional home.
    ul.configure(LedgerConfig {
        ledger_file: ledger_path.clone(),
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

    // Pending usage for deleted s1 must arrive on disk.
    let mut arrived = false;
    for _ in 0..40 {
        if session_reqs_and_input(&ledger_path, "s1", HOUR_12) == (2, 250) {
            arrived = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(arrived, "pending usage for deleted s1 was lost across configure");

    // And the newly added home's transcript is scanned on query.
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
fn round3_899_capture_spanning_ledger_file_change_returns_err() {
    let dir = TempDir::new("899-diff-file");
    let ledger_a = dir.0.join("ledger-a.json");
    let ledger_b = dir.0.join("ledger-b.json");
    dir.write(
        "projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );

    let arm_pause = Arc::new(AtomicBool::new(false));
    let at_barrier = Arc::new(Barrier::new(2));
    let resume_barrier = Arc::new(Barrier::new(2));
    let clock = {
        let arm_pause = Arc::clone(&arm_pause);
        let at_barrier = Arc::clone(&at_barrier);
        let resume_barrier = Arc::clone(&resume_barrier);
        Arc::new(move || {
            if arm_pause.swap(false, Ordering::SeqCst) {
                at_barrier.wait();
                resume_barrier.wait();
            }
            HOUR_13 * 1000
        })
    };

    let ul = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_clock(clock);

    let homes = vec![Home {
        provider: "claude".into(),
        home: dir.0.clone(),
    }];
    ul.configure(LedgerConfig {
        ledger_file: ledger_a.clone(),
        homes: homes.clone(),
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append to s1, pause capture mid-flight, switch ledger_file to ledger_b, then resume capture.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/s1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    arm_pause.store(true, Ordering::SeqCst);
    let ul_bg = ul.clone();
    let cap = std::thread::spawn(move || {
        ul_bg.capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000,
        )
    });
    at_barrier.wait();

    ul.configure(LedgerConfig {
        ledger_file: ledger_b,
        homes,
        agy_home: None,
    });
    resume_barrier.wait();

    let res = cap.join().unwrap();
    assert!(
        res.is_err(),
        "capture spanning a ledger_file change must return Err, got {res:?}"
    );
    ul.stop();
}

#[test]
fn round3_899_configure_different_ledger_file_flushes_old_pending() {
    let dir = TempDir::new("899-flush-old");
    let ledger_a = dir.0.join("ledger-a.json");
    let ledger_b = dir.0.join("ledger-b.json");
    let tx = dir.write(
        "projects/p1/s1.jsonl",
        format!("{}\n", asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10)),
    );

    let ul = UsageLedger::new(
        Arc::new(NoopGemini),
        Arc::new(ThreadsSnapshot::default),
        Arc::new(ProviderQuotaReadings::default),
        || {},
    )
    .with_retry_backoff(Duration::from_secs(60))
    .with_clock(fixed_clock(HOUR_13 * 1000));

    let homes = vec![Home {
        provider: "claude".into(),
        home: dir.0.clone(),
    }];
    ul.configure(LedgerConfig {
        ledger_file: ledger_a.clone(),
        homes: homes.clone(),
        agy_home: None,
    });
    wait_ready(&ul, HOUR_13);

    // Append to s1, hold lock so capture fails (leaves reading in pending), delete s1, release lock.
    std::thread::sleep(Duration::from_millis(2));
    dir.write(
        "projects/p1/s1.jsonl",
        format!(
            "{}\n{}\n",
            asst("2026-12-28T12:10:00Z", "m1", "claude-opus-5-6", 100, 10),
            asst("2026-12-28T12:20:00Z", "m2", "claude-opus-5-6", 200, 20),
        ),
    );
    let held = lock_exclusive(&ledger_a.with_extension("json.lock"));
    assert!(ul
        .capture_session(
            "s1",
            &ProviderQuotaReadings::default(),
            &ThreadsSnapshot::default(),
            HOUR_13 * 1000 + 1000,
        )
        .is_err());
    fs::remove_file(&tx).unwrap();
    drop(held);

    // Switching to ledger_b must flush ledger_a's pending work first.
    ul.configure(LedgerConfig {
        ledger_file: ledger_b,
        homes,
        agy_home: None,
    });
    assert_eq!(session_reqs_and_input(&ledger_a, "s1", HOUR_12), (2, 300));
    ul.stop();
}
