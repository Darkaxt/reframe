use std::fs;
use std::path::PathBuf;

use serde_json::json;

use super::*;

struct Profile(PathBuf);

impl Profile {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("reframe-stage-host-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn roster_data_must_not_turn_unavailable_into_empty() {
    let profile = Profile::new();
    let file = profile.0.join("threads.json");
    assert!(StageServices.read_threads(&profile.0).is_err());
    for invalid in ["not JSON", r#"{"threads":null}"#, r#"{"threads":[{"name":"No ID"}]}"#] {
        fs::write(&file, invalid).unwrap();
        assert!(StageServices.read_threads(&profile.0).is_err(), "{invalid}");
    }
    fs::write(&file, r#"{"threads":[]}"#).unwrap();
    assert!(StageServices.read_threads(&profile.0).unwrap().is_empty());
    fs::write(&file, r#"{"threads":{"first":{"id":"first"}}}"#).unwrap();
    assert_eq!(
        StageServices.read_threads(&profile.0).unwrap(),
        vec![json!({"id":"first"})]
    );
}

fn init_repo(checkout: &Path) {
    fs::create_dir(checkout).unwrap();
    let run = std::process::Command::new("git")
        .args(["init", "--template=", "-b", "main"])
        .current_dir(checkout)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "git init: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn a_path_only_audit_is_historical_even_if_the_path_exists() {
    let profile = Profile::new();
    let checkout = profile.0.join("Source");
    init_repo(&checkout);
    let request = json!({"kind":"request","id":"r1","decision":"wake","auditorId":"aud1",
                         "checkout":checkout.to_string_lossy()});
    let verdict = json!({"kind":"verdict","request":"r1","auditor":"aud1","verdict":"AUTHORIZE",
                         "head":"abcdef0","at":100});
    let unrelated = json!({"kind":"verdict","request":"r1","auditor":"aud2","verdict":"BLOCK",
                           "head":"abcdef0","at":200});
    assert_eq!(StageServices.stage_verdict(&profile.0, &checkout), None);
    fs::write(
        profile.0.join("audits.jsonl"),
        format!("{request}\n{verdict}\n{unrelated}\n"),
    )
    .unwrap();
    assert_eq!(StageServices.stage_verdict(&profile.0, &checkout), None);
}

#[test]
fn audit_request_binds_explicit_checkout_and_stage_rejects_unverified_seats() {
    use crate::{audit, tasks::Tasks};

    let profile = Profile::new();
    let checkout = profile.0.join("source");
    init_repo(&checkout);
    let brief = profile.0.join("brief.md");
    fs::write(&brief, "Synthetic audit brief").unwrap();
    fs::write(
        profile.0.join("threads.json"),
        json!({"threads":[
            {"id":"m1","name":"Stage test","provider":"openai"},
            {"id":"w1","name":"Worker","provider":"openai","openedBy":"m1"}
        ]})
        .to_string(),
    )
    .unwrap();
    let tasks = |session: &str| Tasks {
        dir: profile.0.join("tasks"),
        session_id: session.into(),
    };
    let create = |args: &Value, at| {
        audit::request_with_context(
            &tasks("m1"),
            args,
            None,
            &mut || {
                Ok(json!({"providers":[{"id":"codex","state":"available","windows":[
                    {"status":"current","windowMinutes":10080,"remainingPercent":75.0,"resetsAt":9000.0}
                ]}]}))
            },
            &mut |_| true,
            at,
            |_, _, _| String::new(),
        )
        .unwrap()
    };
    let mut args = json!({"project":"Stage test","head":"abcdef0","base":"0001111","brief_file":brief});
    assert!(create(&args, 1000).starts_with("launch"));
    args["repo_dir"] = json!(checkout);
    assert!(create(&args, 2000).starts_with("launch"));
    let ledger = profile.0.join(audit::LEDGER);
    let text = fs::read_to_string(&ledger).unwrap();
    let receipts: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert!(receipts[0]["checkout"].is_null());
    assert_eq!(receipts[1]["checkout"], json!(checkout));
    assert!(receipts[1]["checkout_location"].is_object());

    let threads: Value = json!({"threads":[
        {"id":"m1","name":"Stage test","provider":"openai"},
        {"id":"w1","name":"Worker","provider":"openai","openedBy":"m1"},
        {"id":"a1","name":"Stage test Auditor","provider":"openai","openedBy":"m1"},
        {"id":"a2","name":"Stage test Auditor","provider":"claude","openedBy":"m1"}
    ]});
    fs::write(profile.0.join("threads.json"), threads.to_string()).unwrap();
    audit::note_verdict(&tasks("a1"), "VERDICT: AUTHORIZE at abcdef0 for stagetest-1000", 3000).unwrap();
    audit::note_verdict(&tasks("w1"), "VERDICT: AUTHORIZE at abcdef0 for stagetest-2000", 4000).unwrap();
    assert_eq!(StageServices.stage_verdict(&profile.0, &checkout), None);
    audit::note_verdict(&tasks("a1"), "VERDICT: AUTHORIZE at abcdef0 for stagetest-2000", 5000).unwrap();
    assert_eq!(
        StageServices.stage_verdict(&profile.0, &checkout).as_deref(),
        Some("AUTHORIZE at abcdef0")
    );
    let wrong = json!({"kind":"verdict","request":"stagetest-2000","auditor":"a1","auditorProvider":"openai",
                       "auditorOpenedBy":"m1","seat":"Fable","verdict":"BLOCK","head":"abcdef0","at":6000});
    let text = fs::read_to_string(&ledger).unwrap();
    fs::write(&ledger, format!("{text}{wrong}\n")).unwrap();
    assert_eq!(
        StageServices.stage_verdict(&profile.0, &checkout).as_deref(),
        Some("AUTHORIZE at abcdef0")
    );
    audit::note_verdict(&tasks("a2"), "VERDICT: BLOCK at abcdef0 for stagetest-2000", 7000).unwrap();
    assert_eq!(
        StageServices.stage_verdict(&profile.0, &checkout).as_deref(),
        Some("BLOCK at abcdef0")
    );
    assert_eq!(StageServices.stage_verdict(&profile.0, &profile.0.join("other")), None);
    fs::rename(&checkout, profile.0.join("original-source")).unwrap();
    init_repo(&checkout);
    assert_eq!(
        StageServices.stage_verdict(&profile.0, &checkout),
        None,
        "a replacement at the same path cannot inherit the audit"
    );
}

#[test]
fn task_fact_requires_an_active_task_owned_by_the_thread_naming_the_exact_issue() {
    let profile = Profile::new();
    let write = |id, owner, status, prompt| {
        let dir = profile.0.join("tasks").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("automation.toml"),
            format!("target_thread_id = \"{owner}\"\nstatus = \"{status}\"\nprompt = \"{prompt}\"\n"),
        )
        .unwrap();
    };
    write("01-other-repo", "first", "ACTIVE", "Watch other-example/roadmap#7");
    write("02-other-issue", "first", "ACTIVE", "Watch example/roadmap#70");
    write("03-other-owner", "second", "ACTIVE", "Watch example/roadmap#7");
    write("04-paused", "first", "PAUSED", "Watch example/roadmap#7");
    let lookup = || {
        StageServices.stage_task(
            &profile.0,
            "first",
            "example/roadmap#7",
            "https://github.com/example/roadmap/issues/7",
        )
    };
    assert_eq!(lookup(), None);
    write("06-exact-issue", "first", "ACTIVE", "Watch EXAMPLE/roadmap#7.");
    assert_eq!(lookup().as_deref(), Some("06-exact-issue"));
    write(
        "05-exact-url",
        "first",
        "ACTIVE",
        "Watch https://github.com/example/roadmap/issues/7.",
    );
    assert_eq!(lookup().as_deref(), Some("05-exact-url"));
}
