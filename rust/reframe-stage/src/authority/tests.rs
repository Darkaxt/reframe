use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use super::*;

struct TempProfile(PathBuf);

impl TempProfile {
    fn new(name: &str) -> Self {
        let suffix = random_hex(8).unwrap();
        let dir = std::env::temp_dir().join(format!("reframe-stage-auth-{name}-{suffix}"));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn history_path(&self, conversation_id: &str) -> PathBuf {
        self.0.join(SESSIONS_DIR).join(format!("{conversation_id}.jsonl"))
    }
}

impl Drop for TempProfile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeHost(Mutex<Result<Vec<Value>, String>>);

impl FakeHost {
    fn new(threads: Vec<Value>) -> Self {
        Self(Mutex::new(Ok(threads)))
    }
    fn set(&self, roster: Result<Vec<Value>, String>) {
        *self.0.lock().unwrap() = roster;
    }
}

impl HostServices for FakeHost {
    fn read_threads(&self, _profile: &Path) -> Result<Vec<Value>, String> {
        self.0.lock().unwrap().clone()
    }
    fn stage_verdict(&self, _profile: &Path, _checkout: &Path) -> Option<String> {
        None
    }
    fn stage_task(&self, _profile: &Path, _thread: &str, _issue: &str, _url: &str) -> Option<String> {
        None
    }
}

struct FakeObserver(Mutex<HashMap<PathBuf, Result<FileIdentity, String>>>);

impl FakeObserver {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
    fn insert(&self, path: &Path, id: FileIdentity) {
        self.0.lock().unwrap().insert(path.to_path_buf(), Ok(id));
    }
    fn insert_err(&self, path: &Path, err: &str) {
        self.0.lock().unwrap().insert(path.to_path_buf(), Err(err.to_owned()));
    }
}

impl IdentityObserver for FakeObserver {
    fn observe(&self, path: &Path) -> Result<FileIdentity, String> {
        self.0
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_else(|| Err(format!("unobserved: {}", path.display())))
    }
}

fn fid(path: &Path, vol: u32, hi: u32, lo: u32) -> FileIdentity {
    FileIdentity {
        canonical_path: path.to_path_buf(),
        volume_serial: vol,
        file_index_high: hi,
        file_index_low: lo,
        file_attributes: 0x20,
        is_reparse_point: false,
    }
}

fn roster(id: &str, conv: &str, folder: &str) -> Value {
    json!({ "id": id, "conversationId": conv, "folder": folder, "name": "Stage" })
}

#[test]
fn exclusive_lease_release_reacquire_and_committed_origin_binding() {
    let temp = TempProfile::new("exclusive");
    let history_path = temp.history_path("conv-1");
    let history_id = fid(&history_path, 1, 0, 20);
    let host = FakeHost::new(vec![roster("t1", "conv-1", "D:/Projects/demo")]);
    let obs = FakeObserver::new();
    obs.insert(temp.path(), fid(temp.path(), 1, 0, 10));
    obs.insert(&history_path, history_id.clone());

    let stages = record::dir(temp.path());
    let writer = Writer::open(&stages).unwrap();
    let claim = SessionClaim {
        thread_id: "t1",
        conversation_id: "conv-1",
        folder: "D:/Projects/demo",
        history: &history_id,
    };

    let lease1 = register_host(temp.path(), &writer, &claim, HistoryOrigin::FreshlyCreated, &host, &obs).unwrap();
    assert_eq!(lease1.generation(), 1);
    assert_eq!(lease1.holder(), LeaseHolder::Host);
    let reg_id = lease1.registration_id().to_owned();

    // Concurrent reopen is refused and leaves generation/lease unchanged.
    assert_eq!(
        reopen_recovery(temp.path(), &writer, &claim, &host, &obs).unwrap_err(),
        AuthorityError::LeaseHeld("t1".into())
    );
    let live = validate_live_lease(temp.path(), &writer, &lease1, &host, &obs).unwrap();
    assert_eq!(live.generation, 1);
    assert_eq!(live.registration_id, reg_id);

    // Legitimate release and recovery reacquisition carries registration_id forward.
    drop(lease1);
    let lease2 = reopen_recovery(temp.path(), &writer, &claim, &host, &obs).unwrap();
    assert_eq!(lease2.generation(), 2);
    assert_eq!(lease2.holder(), LeaseHolder::Recovery);
    assert_eq!(lease2.registration_id(), reg_id);

    // Committed receipt from generation 1 verifies against the same registration_id.
    let verified = verify_committed_origin(
        temp.path(),
        &writer,
        CommittedOrigin {
            thread_id: "t1",
            registration_id: &reg_id,
            origin_generation: 1,
            receipt_id: "rcpt-1",
        },
        &host,
        &obs,
    )
    .unwrap();
    assert_eq!(verified.generation, 2);

    // A fresh registration under the same thread_id gets a new registration_id and rejects old receipts.
    drop(lease2);
    fs::remove_file(stages.join(AUTHORITY_DIR).join("t1.json")).unwrap();
    let lease_new = register_host(temp.path(), &writer, &claim, HistoryOrigin::FreshlyCreated, &host, &obs).unwrap();
    assert_ne!(lease_new.registration_id(), reg_id);
    assert_eq!(
        verify_committed_origin(
            temp.path(),
            &writer,
            CommittedOrigin {
                thread_id: "t1",
                registration_id: &reg_id,
                origin_generation: 1,
                receipt_id: "rcpt-1"
            },
            &host,
            &obs,
        )
        .unwrap_err(),
        AuthorityError::RegistrationMismatch
    );
    drop(lease_new);
    drop(writer);
}

#[test]
fn reopen_requires_matching_caller_session_and_refusal_keeps_state_unchanged() {
    let temp = TempProfile::new("reopen-claim");
    let history_path = temp.history_path("conv-2");
    let history_id = fid(&history_path, 1, 0, 21);
    let host = FakeHost::new(vec![roster("t2", "conv-2", "D:/Projects/demo")]);
    let obs = FakeObserver::new();
    obs.insert(temp.path(), fid(temp.path(), 1, 0, 11));
    obs.insert(&history_path, history_id.clone());

    let stages = record::dir(temp.path());
    let writer = Writer::open(&stages).unwrap();
    let claim = SessionClaim {
        thread_id: "t2",
        conversation_id: "conv-2",
        folder: "D:/Projects/demo",
        history: &history_id,
    };

    // Recovery cannot create a new registration.
    assert_eq!(
        reopen_recovery(temp.path(), &writer, &claim, &host, &obs).unwrap_err(),
        AuthorityError::NotRegistered("t2".into())
    );

    // Non-original origins are refused.
    for origin in [
        HistoryOrigin::Forked,
        HistoryOrigin::Imported,
        HistoryOrigin::Resumed,
        HistoryOrigin::AdoptedFromPath,
        HistoryOrigin::SuppliedId,
    ] {
        assert_eq!(
            register_host(temp.path(), &writer, &claim, origin, &host, &obs).unwrap_err(),
            AuthorityError::NonOriginalHistory(origin)
        );
    }

    let lease1 = register_host(temp.path(), &writer, &claim, HistoryOrigin::FreshlyCreated, &host, &obs).unwrap();
    drop(lease1);

    // Unrelated open history cannot acquire the lease, and generation stays at 1.
    let other_hist = fid(&temp.history_path("conv-2"), 1, 0, 999);
    let bad_claim = SessionClaim {
        history: &other_hist,
        ..claim
    };
    assert!(matches!(
        reopen_recovery(temp.path(), &writer, &bad_claim, &host, &obs),
        Err(AuthorityError::IdentityMismatch { kind: "history", .. })
    ));

    let wrong_conv = SessionClaim {
        conversation_id: "conv-other",
        ..claim
    };
    assert!(matches!(
        reopen_host(temp.path(), &writer, &wrong_conv, &host, &obs),
        Err(AuthorityError::RosterMismatch {
            field: "conversationId",
            ..
        })
    ));

    let reg = read_registration(&stages.join(AUTHORITY_DIR).join("t2.json"), "t2").unwrap();
    assert_eq!(reg.generation, 1);

    // Stale lease detected when generation advances.
    let lease2 = reopen_host(temp.path(), &writer, &claim, &host, &obs).unwrap();
    assert_eq!(lease2.generation(), 2);
    let reg_path = stages.join(AUTHORITY_DIR).join("t2.json");
    let mut bumped = read_registration(&reg_path, "t2").unwrap();
    bumped.generation = 3;
    save_registration(&reg_path, &bumped).unwrap();
    assert_eq!(
        validate_live_lease(temp.path(), &writer, &lease2, &host, &obs).unwrap_err(),
        AuthorityError::StaleLease {
            lease_generation: 2,
            current_generation: 3
        }
    );
    drop(lease2);
    drop(writer);
}

#[test]
fn strict_history_path_and_bidirectional_roster_enforced() {
    let temp = TempProfile::new("roster");
    let stages = record::dir(temp.path());
    let writer = Writer::open(&stages).unwrap();
    let host = FakeHost::new(vec![roster("t3", "conv-3", "D:/Projects/demo")]);
    let obs = FakeObserver::new();
    obs.insert(temp.path(), fid(temp.path(), 2, 0, 10));

    // Arbitrary history path outside agent-sessions/<conversation>.jsonl is rejected.
    let arbitrary = temp.path().join("history.jsonl");
    let arbitrary_id = fid(&arbitrary, 2, 0, 20);
    obs.insert(&arbitrary, arbitrary_id.clone());
    let bad_path_claim = SessionClaim {
        thread_id: "t3",
        conversation_id: "conv-3",
        folder: "D:/Projects/demo",
        history: &arbitrary_id,
    };
    assert!(matches!(
        register_host(
            temp.path(),
            &writer,
            &bad_path_claim,
            HistoryOrigin::FreshlyCreated,
            &host,
            &obs
        ),
        Err(AuthorityError::IdentityMismatch { kind: "history", .. })
    ));

    // Unsafe conversation ID is rejected before composing path.
    let unsafe_claim = SessionClaim {
        conversation_id: "../escape",
        ..bad_path_claim
    };
    assert!(matches!(
        register_host(
            temp.path(),
            &writer,
            &unsafe_claim,
            HistoryOrigin::FreshlyCreated,
            &host,
            &obs
        ),
        Err(AuthorityError::InvalidId {
            kind: "conversation_id",
            ..
        })
    ));

    // Register with canonical agent-sessions/<conv>.jsonl.
    let history_path = temp.history_path("conv-3");
    let history_id = fid(&history_path, 2, 0, 30);
    obs.insert(&history_path, history_id.clone());
    let claim = SessionClaim {
        thread_id: "t3",
        conversation_id: "conv-3",
        folder: "D:/Projects/demo",
        history: &history_id,
    };
    let lease = register_host(temp.path(), &writer, &claim, HistoryOrigin::FreshlyCreated, &host, &obs).unwrap();

    // Ambiguous conversationId shared across two threads is refused.
    host.set(Ok(vec![
        roster("t3", "conv-3", "D:/Projects/demo"),
        roster("t-other", "conv-3", "D:/Projects/demo"),
    ]));
    assert_eq!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs).unwrap_err(),
        AuthorityError::AmbiguousRoster("conversationId", "conv-3".into())
    );

    // Duplicate thread id, unavailable roster, and missing thread are refused.
    host.set(Ok(vec![
        roster("t3", "conv-3", "D:/Projects/demo"),
        roster("t3", "conv-3", "D:/Projects/demo"),
    ]));
    assert_eq!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs).unwrap_err(),
        AuthorityError::AmbiguousRoster("id", "t3".into())
    );

    host.set(Err("threads.json unavailable".into()));
    assert!(matches!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs),
        Err(AuthorityError::RosterUnavailable(_))
    ));

    host.set(Ok(vec![]));
    assert_eq!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs).unwrap_err(),
        AuthorityError::ThreadNotInRoster("t3".into())
    );

    drop(lease);
    drop(writer);
}

#[test]
fn copied_redirected_and_writer_profile_mismatch_refused() {
    let temp = TempProfile::new("copied");
    let other = TempProfile::new("other");
    let history_path = temp.history_path("conv-4");
    let history_id = fid(&history_path, 3, 0, 200);
    let host = FakeHost::new(vec![roster("t4", "conv-4", "D:/Projects/demo")]);
    let obs = FakeObserver::new();
    obs.insert(temp.path(), fid(temp.path(), 3, 0, 100));
    obs.insert(&history_path, history_id.clone());

    let stages = record::dir(temp.path());
    let writer = Writer::open(&stages).unwrap();
    let claim = SessionClaim {
        thread_id: "t4",
        conversation_id: "conv-4",
        folder: "D:/Projects/demo",
        history: &history_id,
    };
    let lease = register_host(temp.path(), &writer, &claim, HistoryOrigin::FreshlyCreated, &host, &obs).unwrap();

    // Copied history / copied profile / reparse profile / unavailable identity / wrong profile writer.
    obs.insert(&history_path, fid(&history_path, 3, 0, 999));
    assert!(matches!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs),
        Err(AuthorityError::IdentityMismatch { kind: "history", .. })
    ));

    obs.insert(&history_path, history_id.clone());
    obs.insert(temp.path(), fid(temp.path(), 9, 0, 100));
    assert!(matches!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs),
        Err(AuthorityError::IdentityMismatch { kind: "profile", .. })
    ));

    let mut reparse = fid(temp.path(), 3, 0, 100);
    reparse.is_reparse_point = true;
    obs.insert(temp.path(), reparse);
    assert!(matches!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs),
        Err(AuthorityError::RedirectedPath { kind: "profile", .. })
    ));

    obs.insert_err(temp.path(), "CreateFileW failed");
    assert!(matches!(
        validate_live_lease(temp.path(), &writer, &lease, &host, &obs),
        Err(AuthorityError::IdentityUnavailable { kind: "profile", .. })
    ));

    assert_eq!(
        validate_live_lease(other.path(), &writer, &lease, &host, &obs).unwrap_err(),
        AuthorityError::WriterProfileMismatch
    );

    // Pre-existing directory at a registration leaf is rejected as redirected/invalid leaf.
    let bad_leaf = stages.join(AUTHORITY_DIR).join("t5.json");
    fs::create_dir_all(&bad_leaf).unwrap();
    let t5_hist = temp.history_path("conv-5");
    let t5_id = fid(&t5_hist, 3, 0, 205);
    let t5_claim = SessionClaim {
        thread_id: "t5",
        conversation_id: "conv-5",
        folder: "D:/Projects/demo",
        history: &t5_id,
    };
    assert!(matches!(
        register_host(
            temp.path(),
            &writer,
            &t5_claim,
            HistoryOrigin::FreshlyCreated,
            &host,
            &obs
        ),
        Err(AuthorityError::RedirectedPath {
            kind: "registration",
            ..
        })
    ));

    drop(lease);
    drop(writer);
}
