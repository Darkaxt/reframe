use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::json;

use super::*;
use crate::audit_tests::{ScriptedGh, ISSUE8};
use crate::authority::{FileIdentity, HistoryOrigin};
use crate::tests::{tests_support::TestHost, Profile, ISSUE};

struct Fixture {
    profile: Profile,
    host: TestHost,
    histories: BTreeMap<&'static str, FileIdentity>,
    checkout: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let profile = Profile::new();
        let histories = BTreeMap::from([
            ("first", file_id(profile.0.join("agent-sessions/first.jsonl"), 2)),
            ("second", file_id(profile.0.join("agent-sessions/second.jsonl"), 3)),
        ]);
        let host = TestHost {
            threads_override: Some(Ok(vec![
                json!({"id":"first","conversationId":"first","folder":"unused"}),
                json!({"id":"second","conversationId":"second","folder":"unused"}),
            ])),
            ..Default::default()
        };
        let checkout = profile.0.join("source");
        crate::audit_tests::init_git_repo(&checkout, "https://github.com/example/roadmap.git");
        Self {
            profile,
            host,
            histories,
            checkout,
        }
    }

    fn profile(&self) -> &Path {
        &self.profile.0
    }

    fn claim(&self, thread: &'static str) -> SessionClaim<'_> {
        SessionClaim {
            thread_id: thread,
            conversation_id: thread,
            folder: "unused",
            history: &self.histories[thread],
        }
    }

    fn register(&self, id: &'static str) -> Result<SessionLease, authority::AuthorityError> {
        let dir = record::dir(self.profile());
        let writer = Writer::open(&dir).unwrap();
        authority::register_host(
            self.profile(),
            &writer,
            &self.claim(id),
            HistoryOrigin::FreshlyCreated,
            &self.host,
            self,
        )
    }

    fn reopen(&self, id: &'static str) -> SessionLease {
        let dir = record::dir(self.profile());
        let writer = Writer::open(&dir).unwrap();
        authority::reopen_recovery(self.profile(), &writer, &self.claim(id), &self.host, self).unwrap()
    }

    fn call(&self, id: &'static str, lease: &SessionLease, args: Value, gh: &ScriptedGh) -> Result<String, Error> {
        call_session_with_gh(
            self.profile(),
            lease,
            &self.claim(id),
            self,
            &self.checkout,
            &args,
            gh,
            &self.host,
        )
    }

    fn read(&self, id: &str) -> Record {
        record::read(&record::dir(self.profile()), id).unwrap()
    }

    fn save(&self, id: &str, record: &Record) {
        let dir = record::dir(self.profile());
        Writer::open(&dir).unwrap().save(id, record).unwrap();
    }
}

impl IdentityObserver for Fixture {
    fn observe(&self, path: &Path) -> Result<FileIdentity, String> {
        if path == self.profile() {
            return Ok(file_id(path.to_owned(), 1));
        }
        self.histories
            .values()
            .find(|identity| identity.canonical_path == path)
            .cloned()
            .ok_or_else(|| "unknown fixture identity".into())
    }
}

fn file_id(canonical_path: PathBuf, index: u32) -> FileIdentity {
    FileIdentity {
        canonical_path,
        volume_serial: 1,
        file_index_high: 0,
        file_index_low: index,
        file_attributes: 0,
        is_reparse_point: false,
    }
}

#[test]
fn passive_registration_preflight_does_not_create_files_and_reports_malformed_records() {
    let profile = Profile::new();
    let dir = record::dir(&profile.0);
    assert!(!authority::has_registration_passive(&profile.0, "first").unwrap());
    assert!(!dir.exists());
    let authority_dir = dir.join("authority");
    std::fs::create_dir_all(&authority_dir).unwrap();
    std::fs::write(authority_dir.join("first.json"), "not JSON").unwrap();
    assert!(authority::has_registration_passive(&profile.0, "first").is_err());
    assert!(!dir.join("writer.lock").exists());
}

#[cfg(any(windows, unix))]
fn redirect_directory(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/j"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "mklink /j: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(any(windows, unix))]
#[test]
fn passive_and_writer_paths_reject_redirected_stage_stores_and_record_leaves() {
    let source = Profile::new();
    let source_dir = record::dir(&source.0);
    let source_entry = Record {
        issue: ISSUE.into(),
        owner_epoch: 1,
        ..Record::default()
    };
    Writer::open(&source_dir).unwrap().save("first", &source_entry).unwrap();
    let profile = Profile::new();
    let dir = record::dir(&profile.0);
    redirect_directory(&dir, &source_dir);
    assert!(crate::inspect(&profile.0, "first").is_err());
    assert!(crate::inspect_all(&profile.0).is_err());
    assert!(Writer::open(&dir).is_err());

    let local = Profile::new();
    let local_dir = record::dir(&local.0);
    let lock = Writer::open(&local_dir).unwrap();
    let leaf = local_dir.join("first.json");
    #[cfg(unix)]
    std::os::unix::fs::symlink(source_dir.join("first.json"), &leaf).unwrap();
    #[cfg(windows)]
    redirect_directory(&leaf, &source_dir);
    assert!(crate::inspect(&local.0, "first").is_err());
    assert!(crate::inspect_all(&local.0).is_err());
    assert!(record::all_strict(&local_dir).is_err());
    assert!(lock.save("first", &Record::default()).is_err());
    assert_eq!(record::read(&source_dir, "first").unwrap().issue, ISSUE);
}

#[test]
fn a_foreign_claim_cannot_send_and_an_offline_session_cannot_claim_its_first_stage() {
    let fixture = Fixture::new();
    let lease = fixture.register("first").unwrap();
    let gh = ScriptedGh::default();
    assert!(matches!(
        fixture.call("second", &lease, json!({"issue":ISSUE,"next":"Wrong session"}), &gh),
        Err(Error::Refused(_))
    ));
    assert_eq!(gh.read_count.get(), 0);
    gh.offline.set(true);
    assert!(matches!(
        fixture.call("first", &lease, json!({"issue":ISSUE,"next":"First claim"}), &gh),
        Err(Error::Offline)
    ));
    assert!(record::read(&record::dir(fixture.profile()), "first").is_err());
    assert!(!record::has_pending_marker(&record::dir(fixture.profile())));
    assert_eq!(gh.edits.borrow().len(), 1);
}

#[test]
fn legacy_paths_cannot_send_native_receipts_and_recovery_only_drains_its_own_queue() {
    let fixture = Fixture::new();
    let first = fixture.register("first").unwrap();
    let second = fixture.register("second").unwrap();
    let gh = ScriptedGh::default();
    fixture.call("first", &first, json!({"issue":ISSUE}), &gh).unwrap();
    fixture.call("second", &second, json!({"issue":ISSUE8}), &gh).unwrap();
    gh.offline.set(true);
    fixture
        .call("first", &first, json!({"next":"First offline update"}), &gh)
        .unwrap();
    fixture
        .call("second", &second, json!({"next":"Second offline update"}), &gh)
        .unwrap();
    let first_receipt = fixture.read("first").pending[0].id.clone();
    let second_receipt = fixture.read("second").pending[0].id.clone();
    assert_ne!(first_receipt, second_receipt);
    gh.offline.set(false);
    crate::flush_with_gh(fixture.profile(), &gh, &fixture.host);
    assert!(matches!(
        crate::handle(
            fixture.profile(),
            "first",
            &json!({"next":"Bypass"}),
            &gh,
            &fixture.host
        ),
        Err(Error::Refused(_))
    ));
    assert_eq!(gh.edits.borrow().len(), 1);
    assert_eq!(fixture.read("first").pending[0].id, first_receipt);
    drop(first);
    let recovery = fixture.reopen("first");
    assert_eq!(recovery.generation(), 2);
    fixture.call("first", &recovery, json!({}), &gh).unwrap();
    assert!(fixture.read("first").pending.is_empty());
    assert_eq!(fixture.read("second").pending[0].id, second_receipt);
    assert!(gh.edits.borrow().last().unwrap().contains("First offline update"));

    gh.offline.set(true);
    fixture
        .call("first", &recovery, json!({"next":"Another committed update"}), &gh)
        .unwrap();
    drop(recovery);
    gh.offline.set(false);
    let dir = record::dir(fixture.profile());
    let second_record = dir.join("second.json");
    let preserved = std::fs::read(&second_record).unwrap();
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert!(
        fixture.read("first").pending.is_empty(),
        "a busy row must not block other rows"
    );
    assert!(gh.edits.borrow().last().unwrap().contains("Another committed update"));
    assert_eq!(std::fs::read(&second_record).unwrap(), preserved);
    assert!(record::has_pending_marker(&dir));

    drop(second);
    let recovery_lease = fixture.reopen("second");
    let writes = gh.edits.borrow().len();
    let reads = gh.read_count.get();
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert_eq!(std::fs::read(&second_record).unwrap(), preserved);
    assert_eq!(gh.edits.borrow().len(), writes);
    assert_eq!(gh.read_count.get(), reads);
    assert!(record::has_pending_marker(&dir));
    drop(recovery_lease);
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert!(fixture.read("second").pending.is_empty());
    assert!(gh.edits.borrow().last().unwrap().contains("Second offline update"));
}

#[test]
fn unverified_checkouts_do_not_supersede_native_receipts_even_in_the_same_generation() {
    use crate::checkout::CheckoutSnapshot::Unknown;
    let old = Pending {
        id: "old".into(),
        arguments: json!({"next":"Before"}),
        checkout_snapshot: Some(Unknown),
        ..Default::default()
    };
    let next = Pending {
        id: "next".into(),
        checkout_snapshot: Some(Unknown),
        ..Default::default()
    };
    let args = crate::parse_args(&json!({"next":"After"})).unwrap();
    let mut queue = vec![old.clone()];
    crate::coalesce(&mut queue, &args, &next, false, true).unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].arguments["next"], "Before");
    crate::coalesce(&mut queue, &args, &next, false, false).unwrap();
    assert!(queue.is_empty());
}

#[test]
fn session_update_replies_and_mentions_use_the_captured_head() {
    for detached in [false, true] {
        let mut fixture = Fixture::new();
        fixture.host.threads_override.as_mut().unwrap().as_mut().unwrap()[1]["name"] = json!("main");
        if detached {
            assert!(std::process::Command::new("git")
                .args(["checkout", "--detach"])
                .current_dir(&fixture.checkout)
                .status()
                .unwrap()
                .success());
        }
        let lease = fixture.register("first").unwrap();
        let gh = ScriptedGh::default();
        fixture.call("first", &lease, json!({"issue":ISSUE}), &gh).unwrap();
        for (offline, prefix) in [(false, "Updated"), (true, "GitHub is offline; update queued")] {
            gh.offline.set(offline);
            let reply = fixture.call("first", &lease, json!({"next":prefix}), &gh).unwrap();
            assert!(reply.starts_with(prefix), "{reply}");
            assert!(
                !reply.contains("Could not read the branch") && !reply.contains("give repository"),
                "{reply}"
            );
            assert_eq!(reply.contains("detached HEAD"), detached, "{reply}");
        }
        let pending = fixture.read("first").pending.pop().unwrap();
        assert_eq!(
            pending.mentioned_threads,
            if detached { vec![] } else { vec![String::from("main")] }
        );
    }
    assert!(!crate::branch_notice(None, true).contains("give repository"));
    assert!(crate::branch_notice(None, false).contains("give repository"));
}

#[test]
fn unrelated_checkout_cannot_redirect_a_new_update_but_the_host_can_replay_the_original() {
    let fixture = Fixture::new();
    let lease = fixture.register("first").unwrap();
    let gh = ScriptedGh::default();
    fixture.call("first", &lease, json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    fixture
        .call("first", &lease, json!({"next":"From the original checkout"}), &gh)
        .unwrap();
    let receipt = fixture.read("first").pending[0].id.clone();
    let unrelated = fixture.profile().join("unrelated");
    crate::audit_tests::init_git_repo(&unrelated, "https://github.com/example/unrelated.git");
    gh.offline.set(false);
    for (checkout, args) in [
        (unrelated.as_path(), json!({"next":"Wrong update"})),
        (unrelated.as_path(), json!({})),
        (Path::new(""), json!({"next":"No checkout"})),
    ] {
        let reads = gh.read_count.get();
        assert!(call_session_with_gh(
            fixture.profile(),
            &lease,
            &fixture.claim("first"),
            &fixture,
            checkout,
            &args,
            &gh,
            &fixture.host
        )
        .is_err());
        assert_eq!(gh.read_count.get(), reads);
        assert_eq!(fixture.read("first").pending[0].id, receipt);
        assert_eq!(fixture.read("first").checkout, fixture.checkout);
        assert_eq!(gh.edits.borrow().len(), 1);
    }
    drop(lease);
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert!(fixture.read("first").pending.is_empty());
    assert!(gh.edits.borrow().last().unwrap().contains("From the original checkout"));
}

#[test]
fn a_changed_committed_receipt_is_preserved_and_never_sent() {
    let fixture = Fixture::new();
    let lease = fixture.register("first").unwrap();
    let gh = ScriptedGh::default();
    fixture.call("first", &lease, json!({"issue":ISSUE}), &gh).unwrap();
    gh.offline.set(true);
    fixture.call("first", &lease, json!({"next":"Original"}), &gh).unwrap();
    let mut entry = fixture.read("first");
    entry.pending[0].arguments["next"] = json!("Edited on disk");
    fixture.save("first", &entry);
    drop(lease);
    gh.offline.set(false);
    assert!(matches!(
        flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host),
        Err(Error::Refused(_))
    ));
    assert_eq!(fixture.read("first").pending[0].arguments["next"], "Edited on disk");
    assert_eq!(gh.edits.borrow().len(), 1);
}

#[test]
fn recovery_finishes_an_interrupted_body_write_without_patching_it_twice() {
    recover_partial_delivery(false);
}

#[test]
fn recovery_finishes_an_interrupted_trusted_comment_without_posting_it_twice() {
    recover_partial_delivery(true);
}

fn recover_partial_delivery(after_comment: bool) {
    let fixture = Fixture::new();
    let lease = fixture.register("first").unwrap();
    let gh = ScriptedGh::default();
    fixture.call("first", &lease, json!({"issue":ISSUE}), &gh).unwrap();
    let selection = fixture.read("first");
    gh.lose_body_reply.set(!after_comment);
    gh.lose_comment_reply.set(after_comment);
    let reply = fixture
        .call(
            "first",
            &lease,
            json!({
                "next":"Recovered checkpoint",
                "decision":{"text":"Resume","reason":"Verified"},
                "met":{"R1":"Passing evidence"},
                "status":"done"
            }),
            &gh,
        )
        .unwrap();
    assert!(reply.contains("update queued"), "{reply}");
    assert!(gh.offline.get());
    assert!(!gh.closed.get(), "closure must not precede the interrupted operation");
    assert_eq!(gh.edits.borrow().len(), 2);
    assert_eq!(gh.comment_posts.get(), if after_comment { 1 } else { 0 });
    let interrupted = fixture.read("first");
    assert_eq!(interrupted.issue, selection.issue);
    assert_eq!(interrupted.owner_epoch, selection.owner_epoch);
    assert_eq!(interrupted.pending.len(), 1);
    let pending = &interrupted.pending[0];
    assert!(pending.started);
    let origin = pending.session_origin.as_ref().unwrap();
    assert_eq!(origin.receipt, pending.id);
    assert_eq!(origin.generation, lease.generation());
    assert_eq!(origin.owner.registration, lease.registration_id());
    let body_before_reopen = gh.edits.borrow().last().unwrap().clone();
    assert!(body_before_reopen.contains(&format!("<!-- reframe-stage:{}:update:", pending.id)));

    drop(lease);
    let recovery = fixture.reopen("first");
    assert_eq!(recovery.registration_id(), origin.owner.registration);
    assert_eq!(recovery.generation(), origin.generation + 1);
    assert_eq!(fixture.read("first").pending[0].session_origin.as_ref(), Some(origin));
    gh.offline.set(false);
    fixture.call("first", &recovery, json!({}), &gh).unwrap();

    let finished = fixture.read("first");
    assert_eq!(finished.issue, selection.issue);
    assert_eq!(finished.owner_epoch, selection.owner_epoch);
    assert!(finished.pending.is_empty());
    assert!(finished.last_error.is_empty());
    assert!(finished.closed && !finished.open && gh.closed.get());
    assert_eq!(gh.edits.borrow().len(), 2, "the body PATCH was duplicated");
    assert_eq!(finished.body, body_before_reopen);
    assert!(finished.body.contains("**Next:** Recovered checkpoint"));
    assert!(crate::body::criteria(&finished.body).any(|(id, _, open)| id == "R1" && !open));
    assert_eq!(
        gh.comment_posts.get(),
        2,
        "decision and evidence must each be posted exactly once"
    );
    let comments = gh.comments.borrow();
    for (text, kind) in [
        ("**Stage decision:** Resume — Verified", "decision"),
        ("**Stage evidence (R1):** Passing evidence", "R1"),
    ] {
        let expected = format!("{text}\n\n<!-- reframe-stage:{}:{kind} -->", pending.id);
        assert_eq!(comments.iter().filter(|comment| comment["body"] == expected).count(), 1);
    }
    assert!(!record::has_pending_marker(&record::dir(fixture.profile())));
}

#[test]
fn interrupted_takeover_fences_the_previous_owner_before_retirement() {
    let fixture = Fixture::new();
    let former = fixture.register("first").unwrap();
    let successor = fixture.register("second").unwrap();
    let gh = ScriptedGh::default();
    fixture.call("first", &former, json!({"issue":ISSUE}), &gh).unwrap();
    let prior = fixture.read("first");
    fixture
        .call("second", &successor, json!({"issue":ISSUE,"take_over":true}), &gh)
        .unwrap();
    let acquired = fixture.read("second");
    assert_eq!(acquired.issue, prior.issue);
    assert_eq!(acquired.owner_epoch, prior.owner_epoch + 1);
    assert_eq!(fixture.read("first").owner_epoch, 0);

    // Reconstruct the durable intermediate image after the new owner was written but before old-row retirement.
    fixture.save("first", &prior);
    let reply = fixture.call("first", &former, json!({"next":"Stale owner must not write"}), &gh);
    assert!(matches!(reply, Err(Error::Refused(text)) if text.contains("owns")));
    assert_eq!(gh.edits.borrow().len(), 1);
    assert_eq!(gh.comment_posts.get(), 0);
    assert!(fixture.read("first").pending.is_empty());
    assert_eq!(fixture.read("second").owner_epoch, acquired.owner_epoch);

    fixture
        .call("second", &successor, json!({"next":"Current owner can write"}), &gh)
        .unwrap();
    assert_eq!(fixture.read("first").owner_epoch, 0);
    assert_eq!(fixture.read("second").owner_epoch, acquired.owner_epoch);
    let edits = gh.edits.borrow();
    assert_eq!(edits.len(), 2);
    assert!(edits.last().unwrap().contains("Current owner can write"));
    assert!(!edits.last().unwrap().contains("Stale owner"));
}

#[test]
fn a_legacy_body_marker_does_not_authorize_sending_or_retiring_missing_effects() {
    let fixture = Fixture::new();
    let gh = ScriptedGh::default();
    gh.lose_body_reply.set(true);
    let change = json!({"issue":ISSUE,"next":"Later","decision":{"text":"Resume","reason":"Verified"}});
    crate::handle(fixture.profile(), "first", &change, &gh, &fixture.host).unwrap();
    let legacy = fixture.read("first");
    let receipt = legacy.pending[0].id.clone();
    assert!(legacy.pending[0].started);
    assert!(fixture.register("first").unwrap_err().to_string().contains(&receipt));
    assert_eq!(fixture.read("first").pending[0].id, receipt);

    // Reproduce a mixed store from an older registration producer, without adopting its legacy receipt.
    let mut empty = legacy.clone();
    empty.pending.clear();
    fixture.save("first", &empty);
    let lease = fixture.register("first").unwrap();
    fixture.save("first", &legacy);
    gh.offline.set(false);
    let reads = gh.read_count.get();
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert_eq!(
        gh.read_count.get(),
        reads,
        "a live lease also fences mixed-store readback"
    );
    assert_eq!(fixture.read("first").pending[0].id, receipt);
    assert!(fixture
        .call("first", &lease, json!({"next":"New update"}), &gh)
        .is_err());
    drop(lease);
    let Error::Refused(conflict) =
        flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap_err()
    else {
        panic!("expected a held legacy receipt");
    };
    assert!(
        conflict.contains(&receipt) && conflict.contains("comment"),
        "{conflict}"
    );
    assert_eq!(fixture.read("first").pending[0].id, receipt);
    assert_eq!(gh.comment_posts.get(), 0);
    assert_eq!(gh.edits.borrow().len(), 2);

    // Exact readback of every intended effect permits only local retirement; no remote write is made.
    gh.comments.borrow_mut().push(json!({
        "body":format!("**Stage decision:** Resume — Verified\n\n<!-- reframe-stage:{receipt}:decision -->"),
        "author_association":"OWNER","user":{"login":"example"}
    }));
    flush_committed_with_gh(fixture.profile(), &fixture, &gh, &fixture.host).unwrap();
    assert!(fixture.read("first").pending.is_empty());
    assert_eq!(gh.comment_posts.get(), 0);
    assert_eq!(gh.edits.borrow().len(), 2);
}
