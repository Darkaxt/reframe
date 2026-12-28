//! Cross-process plan review seat admission (#401 C6).
//!
//! Shares atomic seat admission with deployment `request_audit` via crash-safe kernel `fs2` file locks scoped to the
//! profile directory (`audit-deploy.lock`, `audit-seat.lock`). Lock order is always `deploy` before `seat`:
//! - Deployment acquires `deploy` (asserting intent, blocking new plans) then `seat` (kernel-blocking until an
//!   in-flight plan finishes).
//! - Plan checks `deploy` non-blockingly, acquires `seat` non-blockingly, checks `audits.jsonl` strictly (missing OK;
//!   unreadable or corrupt fails closed) for any dispatched deployment without a verdict, then releases `deploy` while
//!   holding `seat` for one reviewer send.
//! - Status queries and verdict recording never wait on plan locks; plans never schedule tasks or modify the ledger.

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::path::Path;

use fs2::FileExt;
use serde_json::Value;

const DEPLOY_LOCK: &str = "audit-deploy.lock";
const SEAT_LOCK: &str = "audit-seat.lock";

/// Owned RAII seat guard for a single plan reviewer send.
/// Dropping `PlanSeat` releases `audit-seat.lock` immediately.
#[derive(Debug)]
pub(crate) struct PlanSeat {
    pub model: &'static str,
    pub provider: &'static str,
    _seat_lock: File,
}

/// Owned RAII guard held by deployment `request_audit` while dispatching.
/// Field order ensures `audit-seat.lock` is released before `audit-deploy.lock`.
pub(super) struct DeployGuard {
    _seat: File,
    _deploy: File,
}

fn open_lock_file(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|err| format!("Could not open lock file {} ({err}).", path.display()))
}

fn is_lock_busy(err: &std::io::Error) -> bool {
    err.kind() == fs2::lock_contended_error().kind()
        || err.kind() == ErrorKind::WouldBlock
        || matches!(err.raw_os_error(), Some(32 | 33))
}

fn try_lock_exclusive(path: &Path) -> Result<Option<File>, String> {
    let file = open_lock_file(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => Ok(Some(file)),
        Err(err) if is_lock_busy(&err) => Ok(None),
        Err(err) => Err(format!("Could not lock {} ({err}).", path.display())),
    }
}

fn lock_exclusive_blocking(path: &Path) -> Result<File, String> {
    let file = open_lock_file(path)?;
    file.lock_exclusive()
        .map_err(|err| format!("Could not lock {} ({err}).", path.display()))?;
    Ok(file)
}

/// Acquires deployment intent (`audit-deploy.lock`) then the active seat (`audit-seat.lock`).
/// Blocks new plans immediately and kernel-waits for any in-flight plan to finish before deployment dispatch.
pub(super) fn acquire_deployment(profile: &Path) -> Result<DeployGuard, String> {
    let deploy = lock_exclusive_blocking(&profile.join(DEPLOY_LOCK))?;
    let seat = lock_exclusive_blocking(&profile.join(SEAT_LOCK))?;
    Ok(DeployGuard {
        _seat: seat,
        _deploy: deploy,
    })
}

/// Reads the shell's OpenAI model list from `<profile>/models.json` (same path and shape as `threads.rs`).
fn read_openai_models(profile: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(profile.join("models.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let list = value["openai"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    Some(list)
}

/// Reads `<profile>/audits.jsonl` strictly for plan admission: missing file is OK (no deployments yet),
/// while an unreadable or corrupt existing ledger fails closed.
fn read_ledger_strict(profile: &Path) -> Result<Vec<Value>, String> {
    let path = profile.join(super::LEDGER);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(format!(
                "Plan review unavailable: audit ledger {} could not be read ({err}).",
                path.display()
            ));
        }
    };
    let mut entries = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let entry: Value = serde_json::from_str(trimmed).map_err(|err| {
            format!(
                "Plan review unavailable: audit ledger {} is corrupt at line {} ({err}).",
                path.display(),
                idx + 1
            )
        })?;
        entries.push(entry);
    }
    Ok(entries)
}

fn active_deployment(entries: &[Value]) -> Option<&Value> {
    entries.iter().find(|entry| {
        entry["kind"] == "request"
            && matches!(super::field(entry, "decision"), "launch" | "wake")
            && super::answer(entries, entry).is_none()
    })
}

/// Admits one plan reviewer send on the shared Reframe auditor seat (Codex Astra only).
/// Caller must hold the returned `PlanSeat` only for a single reviewer send, never during author work.
pub(crate) fn admit_plan(profile: &Path, session_id: &str) -> Result<PlanSeat, String> {
    let openai_models = read_openai_models(profile);
    let mut quota = || {
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        let exe = reframe_services::quota::coordinator_executable(&local)
            .ok_or_else(|| "LLM Coordinator is not installed".to_string())?;
        reframe_services::quota::read_codex_usage(&exe, reframe_services::quota::TIMEOUT)
    };
    admit_plan_with(
        profile,
        session_id,
        openai_models.as_deref(),
        &mut quota,
        crate::tasks::now_ms(),
    )
}

pub(super) fn admit_plan_with(
    profile: &Path,
    session_id: &str,
    openai_models: Option<&[String]>,
    quota: &mut dyn FnMut() -> Result<Value, String>,
    now_ms: i64,
) -> Result<PlanSeat, String> {
    let threads = super::read_threads(profile)?;
    let me = threads
        .iter()
        .find(|t| super::field(t, "id") == session_id)
        .ok_or("This thread is not in Reframe's thread list yet; try again in a moment.")?;
    if !super::field(me, "openedBy").is_empty() {
        let manager = super::root_manager(&threads, me);
        return Err(format!(
            "Only manager threads (ones the user opened) may use the shared auditor seat: hand the plan to \"{}\" \
             instead.",
            super::field(manager, "name")
        ));
    }

    // Only Codex Astra has an eligible isolated subscription transport (never assume Fable API billing).
    let seat = super::SEATS
        .iter()
        .find(|s| s.quota == "codex" && s.provider == "openai")
        .ok_or("Codex Astra auditor seat is not configured.")?;

    let reading = quota().map_err(|why| format!("Plan review unavailable: quota could not be read ({why})."))?;
    let root = if reading.get("quota").is_some() {
        &reading["quota"]
    } else {
        &reading
    };
    let providers = root["providers"].as_array().cloned().unwrap_or_default();
    let now = now_ms as f64 / 1000.0;
    let mut status = super::seat_status(providers.iter().find(|p| p["id"] == seat.quota), now);
    if openai_models.is_some_and(|m| !m.is_empty() && !m.iter().any(|id| id == seat.model)) {
        status = super::SeatStatus {
            eligible: false,
            eligible_at: None,
            note: format!("{} is not offered", seat.model),
            ..status
        };
    }
    if super::choose_seat(std::slice::from_ref(&status)).is_none() {
        return Err(format!(
            "Plan review unavailable: {} is not eligible ({}).",
            seat.label, status.note
        ));
    }

    // Atomic lock order: deploy intent first, then active seat; release deploy intent once seat is held.
    let deploy_lock = try_lock_exclusive(&profile.join(DEPLOY_LOCK))?
        .ok_or_else(|| "Plan review unavailable: a deployment audit is pending or active.".to_string())?;
    let seat_lock = try_lock_exclusive(&profile.join(SEAT_LOCK))?
        .ok_or_else(|| "Plan review unavailable: the shared auditor seat is busy.".to_string())?;

    let entries = read_ledger_strict(profile)?;
    if let Some(active) = active_deployment(&entries) {
        return Err(format!(
            "Plan review unavailable: deployment audit {} for {} is active without a verdict.",
            super::field(active, "id"),
            super::field(active, "project")
        ));
    }

    drop(deploy_lock);
    Ok(PlanSeat {
        model: seat.model,
        provider: seat.provider,
        _seat_lock: seat_lock,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::Tasks;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn fixture_tasks(dir: &Path, id: &str) -> Tasks {
        Tasks {
            dir: dir.join("tasks"),
            session_id: id.into(),
        }
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct Profile(PathBuf);
    impl std::ops::Deref for Profile {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }
    impl Drop for Profile {
        fn drop(&mut self) {
            if let Err(e) = std::fs::remove_dir_all(&self.0) {
                if !std::thread::panicking() {
                    panic!("Cannot clean admission fixture: {e}");
                }
            }
        }
    }
    fn temp_profile() -> Profile {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("reframe-admission-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("tasks")).unwrap();
        Profile(dir)
    }

    fn write_threads(dir: &Path, extra: Value) {
        let mut list = vec![json!({ "id": "m1", "name": "Reframe", "provider": "claude", "openedBy": null })];
        if let Value::Array(more) = extra {
            list.extend(more);
        }
        std::fs::write(dir.join("threads.json"), json!({ "threads": list }).to_string()).unwrap();
    }

    fn window(minutes: f64, remaining: f64, resets: f64) -> Value {
        json!({ "status": "current", "windowMinutes": minutes, "remainingPercent": remaining, "resetsAt": resets })
    }

    fn quota(codex: (f64, f64), claude: (f64, f64)) -> Value {
        json!({ "ok": true, "quota": { "providers": [
            { "id": "codex", "state": "available", "windows": [window(300.0, codex.0, 2000.0), window(10080.0, codex.1, 9000.0)] },
            { "id": "claude", "state": "available", "windows": [window(300.0, claude.0, 3000.0), window(10080.0, claude.1, 8000.0)] },
        ] } })
    }

    #[test]
    fn plan_seat_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<PlanSeat>();
    }

    #[test]
    fn admits_codex_astra_only_and_checks_owner() {
        let dir = temp_profile();
        write_threads(
            &dir,
            json!([{ "id": "w1", "name": "Worker", "provider": "openai", "openedBy": "m1" }]),
        );

        let mut ok_quota = || Ok(quota((50.0, 75.0), (50.0, 90.0)));
        let seat = admit_plan_with(&dir, "m1", None, &mut ok_quota, 1_000).unwrap();
        assert_eq!(seat.provider, "openai");
        assert_eq!(seat.model, "gpt-6.3-astra");
        assert!(!dir.join(super::super::LEDGER).exists());
        drop(seat);

        // Fable-only eligibility must not admit a plan (no Fable API billing assumption).
        let mut fable_only = || Ok(quota((5.0, 10.0), (80.0, 90.0)));
        let err = admit_plan_with(&dir, "m1", None, &mut fable_only, 1_000).unwrap_err();
        assert!(err.contains("Astra 6.3"), "unexpected error: {err}");

        // Non-manager thread is rejected and pointed to its root manager.
        let err = admit_plan_with(&dir, "w1", None, &mut ok_quota, 1_000).unwrap_err();
        assert!(err.contains("Reframe"), "unexpected error: {err}");

        // Model catalog excluding Astra rejects admission.
        let offered = vec!["gpt-6.2-sol".to_string()];
        let err = admit_plan_with(&dir, "m1", Some(&offered), &mut ok_quota, 1_000).unwrap_err();
        assert!(err.contains("not offered"), "unexpected error: {err}");
    }

    #[test]
    fn corrupt_or_unreadable_ledger_fails_closed() {
        let dir = temp_profile();
        write_threads(&dir, json!([]));
        let mut ok_quota = || Ok(quota((50.0, 75.0), (50.0, 56.0)));

        // Corrupt JSON line fails closed rather than treating the ledger as empty.
        std::fs::write(dir.join(super::super::LEDGER), "{not-json\n").unwrap();
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 5_000).unwrap_err();
        assert!(err.contains("corrupt"), "unexpected error: {err}");

        // Unreadable path (directory where ledger file is expected) fails closed.
        std::fs::remove_file(dir.join(super::super::LEDGER)).unwrap();
        std::fs::create_dir(dir.join(super::super::LEDGER)).unwrap();
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 5_100).unwrap_err();
        assert!(err.contains("could not be read"), "unexpected error: {err}");
    }

    #[test]
    fn ledger_dispatched_without_verdict_blocks_plan_until_verdict() {
        let dir = temp_profile();
        write_threads(
            &dir,
            json!([{ "id": "a1", "name": "Reframe Auditor", "model": "gpt-6.3-astra", "effort": "high", "provider": "openai", "openedBy": "m1" }]),
        );
        let brief = dir.join("brief.md");
        std::fs::write(&brief, "Deployment brief").unwrap();
        let tasks = fixture_tasks(&dir, "m1");
        let mut ok_quota = || Ok(quota((50.0, 75.0), (50.0, 56.0)));
        let mut post = |_: &[u8]| true;

        let out = super::super::request(
            &tasks,
            &json!({ "project": "Reframe", "head": "1111111", "base": "0000000", "brief_file": brief }),
            None,
            &mut ok_quota,
            &mut post,
            10_000,
        )
        .unwrap();
        assert!(out.starts_with("wake:"), "unexpected output: {out}");

        // Active deployment in ledger blocks plan admission.
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 10_500).unwrap_err();
        assert!(err.contains("active without a verdict"), "unexpected error: {err}");

        // Recording a verdict clears the active deployment and allows plan admission again.
        let auditor_tasks = fixture_tasks(&dir, "a1");
        let note = super::super::note_verdict(
            &auditor_tasks,
            "VERDICT: AUTHORIZE at 1111111 for reframe-10000",
            11_000,
        )
        .unwrap();
        assert!(note.contains("recorded"), "unexpected note: {note}");

        let seat = admit_plan_with(&dir, "m1", None, &mut ok_quota, 11_500).unwrap();
        assert_eq!(seat.model, "gpt-6.3-astra");
    }

    #[test]
    fn contention_plan_first_then_deployment_blocks_new_plans_and_never_blocks_status_or_verdict() {
        let dir = temp_profile();
        write_threads(
            &dir,
            json!([{ "id": "a1", "name": "Reframe Auditor", "model": "gpt-6.3-astra", "effort": "high", "provider": "openai", "openedBy": "m1" }]),
        );
        let brief = dir.join("brief.md");
        std::fs::write(&brief, "Deployment brief").unwrap();
        let mut ok_quota = || Ok(quota((50.0, 75.0), (50.0, 56.0)));

        // 1. Plan 1 acquires the seat first.
        let plan1 = admit_plan_with(&dir, "m1", None, &mut ok_quota, 20_000).unwrap();

        // 2. Deployment arrives while Plan 1 is in-flight; kernel-blocks on audit-seat.lock after taking deploy lock.
        let deploy_dir = dir.clone();
        let deploy_brief = brief.clone();
        let deploy_handle = std::thread::spawn(move || {
            let tasks = fixture_tasks(&deploy_dir, "m1");
            let mut q = || Ok(quota((50.0, 75.0), (50.0, 56.0)));
            let mut post = |_: &[u8]| true;
            super::super::request(
                &tasks,
                &json!({ "project": "Reframe", "head": "2222222", "base": "1111111", "brief_file": deploy_brief }),
                None,
                &mut q,
                &mut post,
                20_100,
            )
        });

        // Yield until deployment has asserted intent (acquired audit-deploy.lock).
        let deploy_lock_path = dir.join(DEPLOY_LOCK);
        let start = Instant::now();
        while try_lock_exclusive(&deploy_lock_path).unwrap().is_some() {
            assert!(
                !deploy_handle.is_finished() && start.elapsed() < Duration::from_secs(10),
                "deployment never took intent"
            );
            std::thread::yield_now();
        }

        // 3. While Plan 1 is active and deployment is waiting:
        //    - New plan is blocked immediately by deployment intent.
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 20_200).unwrap_err();
        assert!(
            err.contains("deployment audit is pending or active"),
            "unexpected error: {err}"
        );

        //    - Status query does not wait for Plan 1.
        let status_tasks = fixture_tasks(&dir, "m1");
        let mut post = |_: &[u8]| true;
        let status_out = super::super::request(
            &status_tasks,
            &json!({ "project": "Reframe", "status": true }),
            None,
            &mut ok_quota,
            &mut post,
            20_250,
        )
        .unwrap();
        assert!(
            status_out.contains("\"project\":\"Reframe\""),
            "unexpected status: {status_out}"
        );

        //    - Verdict recording does not wait for Plan 1.
        let auditor_tasks = fixture_tasks(&dir, "a1");
        let note = super::super::note_verdict(&auditor_tasks, "VERDICT: AUTHORIZE at 1111111 for reframe-old", 20_260)
            .unwrap();
        assert!(note.contains("recorded"), "unexpected note: {note}");

        // 4. Plan 1 finishes and releases the seat; deployment completes.
        drop(plan1);
        let deploy_out = deploy_handle.join().unwrap().unwrap();
        assert!(
            deploy_out.starts_with("wake:"),
            "unexpected deploy output: {deploy_out}"
        );

        // 5. After deployment dispatches, a new plan is blocked by the unanswered ledger entry.
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 20_300).unwrap_err();
        assert!(err.contains("active without a verdict"), "unexpected error: {err}");
    }

    #[test]
    fn contention_deployment_first_blocks_plan_and_two_plans_contend() {
        let dir = temp_profile();
        write_threads(&dir, json!([]));
        let brief = dir.join("brief.md");
        std::fs::write(&brief, "Deployment brief").unwrap();

        // Order B: Deployment acquires locks first and holds them during dispatch.
        let (entered_c, entered) = std::sync::mpsc::channel();
        let (release, release_c) = std::sync::mpsc::channel();
        let deploy_dir = dir.clone();
        let deploy_brief = brief.clone();

        let deploy_handle = std::thread::spawn(move || {
            let tasks = fixture_tasks(&deploy_dir, "m1");
            let mut q = || Ok(quota((50.0, 75.0), (50.0, 56.0)));
            let mut post = |_: &[u8]| {
                entered_c.send(()).unwrap();
                release_c.recv_timeout(Duration::from_secs(10)).unwrap();
                true
            };
            super::super::request(
                &tasks,
                &json!({ "project": "Reframe", "head": "3333333", "base": "2222222", "brief_file": deploy_brief }),
                None,
                &mut q,
                &mut post,
                30_000,
            )
        });

        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut ok_quota = || Ok(quota((50.0, 75.0), (50.0, 56.0)));
        let err = admit_plan_with(&dir, "m1", None, &mut ok_quota, 30_100).unwrap_err();
        assert!(
            err.contains("deployment audit is pending or active"),
            "unexpected error: {err}"
        );
        release.send(()).unwrap();
        assert!(deploy_handle.join().unwrap().unwrap().starts_with("launch:"));

        // Two plans contending on a separate clean profile: second is rejected while first holds the seat.
        let other = temp_profile();
        write_threads(&other, json!([]));
        let first = admit_plan_with(&other, "m1", None, &mut ok_quota, 31_000).unwrap();
        let err = admit_plan_with(&other, "m1", None, &mut ok_quota, 31_100).unwrap_err();
        assert!(err.contains("busy"), "unexpected error: {err}");
        drop(first);
        let second = admit_plan_with(&other, "m1", None, &mut ok_quota, 31_200).unwrap();
        assert_eq!(second.model, "gpt-6.3-astra");
    }
}
