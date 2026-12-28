use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::json;

use super::format::{
    format_number, render_claude_management_skill, render_facts, FactsInput, CLAUDE_HOOK_TEXT_LIMIT, FACTS_NOTE_LIMIT,
    FREQUENT_COMPACTIONS_24H,
};
use super::role::{can_query, resolve, Role};
use super::skills::{
    compare_attached, load_all, management_skills_for_role, parse_skill, unlabelled_must_invoke, AttachedStatus,
    SkillRoots,
};
use super::store;
use super::transcript::{
    for_each_line_backward, inspect_claude_reader, seed_claude_compactions, PeriodStart, TAIL_READ_LIMIT,
};
use super::{build_claude_skill_hooks, call_at, tool, ThreadFacts};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "reframe-thread-facts-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, content).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn utc_zero(_ms: i64) -> i32 {
    0
}

#[test]
fn bounded_backward_read_stops_at_limit_and_skips_partial_edge_line() {
    let mut data = Vec::new();
    for i in 0..50 {
        data.extend_from_slice(format!("line-{i:04}-{}\n", "x".repeat(40)).as_bytes());
    }
    let mut seen = Vec::new();
    let read = for_each_line_backward(&mut Cursor::new(&data), 200, |line| {
        seen.push(String::from_utf8_lossy(line).into_owned());
        true
    })
    .unwrap();
    assert_eq!(read, 200);
    assert_eq!(seen[0], format!("line-0049-{}", "x".repeat(40)));
    assert!(seen.iter().all(|l| l.starts_with("line-00")));
    assert!(seen.len() >= 3 && seen.len() <= 5);
}

#[test]
fn moved_history_compactions_are_seeded_together_with_main_transcript() {
    let dir = TempDir::new("history");
    let main = dir.write(
        "sess-1.jsonl",
        concat!(
            r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T02:00:00Z","compactMetadata":{"preTokens":300000}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary","isSidechain":true,"timestamp":"2026-12-28T02:05:00Z","compactMetadata":{"preTokens":50000}}"#,
            "\n",
        ),
    );
    dir.write(
        "sess-1/history/history.jsonl",
        concat!(
            r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T00:30:00Z","compactMetadata":{"preTokens":280000}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T01:15:00Z","compactMetadata":{"preTokens":310000}}"#,
            "\n",
        ),
    );
    let times = seed_claude_compactions(&main, 1024 * 1024);
    assert_eq!(times.len(), 3, "sidechain boundary must be excluded");
    assert!(times[0] < times[1] && times[1] < times[2]);
}

#[test]
fn transcript_inspection_reads_previous_start_size_peak_window_and_parts() {
    let log = concat!(
        r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T01:00:00Z","compactMetadata":{"preTokens":363000,"postTokens":12000}}"#,
        "\n",
        r#"{"type":"user","isCompactSummary":true,"message":{"role":"user","content":"summary text here"}}"#,
        "\n",
        r#"{"type":"attachment","attachment":{"type":"invoked_skills","skills":[{"name":"alpha","content":"Base directory for this skill: /a\n\nalpha body"}]}}"#,
        "\n",
        r#"{"type":"attachment","attachment":{"type":"instructions","files":[]},"rendered":"instructions block"}"#,
        "\n",
        r#"{"type":"assistant","message":{"usage":{"input_tokens":6000,"cache_read_input_tokens":120000,"cache_creation_input_tokens":20000}}}"#,
        "\n",
        // Sidechain assistant after boundary must not replace the main start size.
        r#"{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":999999}}}"#,
        "\n",
        // A newer boundary without an assistant line yet: figures still come from the previous period.
        r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T02:00:00Z","compactMetadata":{"preTokens":320000,"postTokens":9000}}"#,
        "\n",
    );
    let snap = inspect_claude_reader(&mut Cursor::new(log.as_bytes()), TAIL_READ_LIMIT);
    let start = snap.period_start.expect("previous period start");
    assert_eq!(start.start_tokens, 146_000);
    assert_eq!(start.window_tokens, Some(363_000));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "skills"));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "instructions"));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "summary"));
    assert_eq!(snap.attached_skills.len(), 1);
    assert_eq!(snap.attached_skills[0].0, "alpha");
}

#[test]
fn compares_current_outdated_cut_and_uncomparable_skill_copies() {
    let disk = parse_skill(
        "---\r\nname: alpha\r\ndescription: test\r\n---\r\n# Alpha\r\nLine two.\r\n",
        Path::new("skills/alpha/SKILL.md"),
        "alpha",
    )
    .unwrap();
    let attached_current = "Base directory for this skill: /skills/alpha\n\n# Alpha\nLine two.\n";
    assert_eq!(compare_attached(attached_current, Some(&disk)), AttachedStatus::Current);

    let attached_outdated = "Base directory for this skill: /skills/alpha\n\n# Alpha\nOld version.\n";
    assert_eq!(
        compare_attached(attached_outdated, Some(&disk)),
        AttachedStatus::Outdated
    );

    // Both endings Claude Code writes.
    for end in [
        "[... skill content truncated for compaction; use Read on the skill path if you need the full text]",
        "[... skill content truncated for compaction. Its Path is a label, not a file. Call the skill again.]",
    ] {
        let cut = format!("Base directory for this skill: /skills/alpha\n\n# Alpha\n\n{end}");
        assert_eq!(compare_attached(&cut, Some(&disk)), AttachedStatus::Cut);
    }
    let with_arguments = format!("{attached_current}\n\nARGUMENTS: do it");
    assert_eq!(compare_attached(&with_arguments, Some(&disk)), AttachedStatus::Current);
    let filled = parse_skill(
        "---\nname: beta\n---\nRun ${CLAUDE_SKILL_DIR}/x.py for $ARGUMENTS now. End.\n",
        Path::new("/skills/beta/SKILL.md"),
        "beta",
    )
    .unwrap();
    let called = "Base directory for this skill: /skills/beta\n\nRun /skills/beta/x.py for the job now. End.";
    assert_eq!(compare_attached(called, Some(&filled)), AttachedStatus::Current);
    assert_eq!(
        compare_attached(&called.replace("End.", "Old end."), Some(&filled)),
        AttachedStatus::Outdated
    );

    assert_eq!(compare_attached(attached_current, None), AttachedStatus::Uncomparable);
}

#[test]
fn resolves_the_role_from_the_place_the_record_and_the_auditor_lookup() {
    let dir = TempDir::new("roles");
    let threads = vec![
        json!({ "id": "mgr-1", "name": "Alpha", "provider": "claude", "openedBy": null, "parent": null, "role": null, "named": true }),
        json!({ "id": "wrk-1", "name": "Build worker", "provider": "gemini", "openedBy": "mgr-1", "parent": "mgr-1", "role": "worker", "named": true }),
        // Opened by mgr-1 as a worker, then dragged to the top level -> becomes manager.
        json!({ "id": "moved-1", "name": "Promoted", "provider": "claude", "openedBy": "mgr-1", "parent": null, "role": "worker", "named": true }),
        // Auditor found via audit::find_auditor ("Alpha Auditor").
        json!({ "id": "aud-1", "name": "Alpha Auditor", "provider": "openai", "openedBy": "mgr-1", "parent": "mgr-1", "role": null, "named": true }),
        // Under another thread with no role recorded -> service thread, also one the user opened and moved there.
        json!({ "id": "srv-1", "name": "Backend", "provider": "claude", "openedBy": "mgr-1", "parent": "mgr-1", "role": null, "named": true }),
        json!({ "id": "own-1", "name": "Index", "provider": "claude", "openedBy": null, "parent": "mgr-1", "role": null, "named": true }),
        json!({ "id": "run-1", "name": "Sync 12-28", "provider": "claude", "openedBy": "mgr-1", "parent": "mgr-1", "role": null, "runOf": "sync", "named": true }),
    ];
    let mgr = resolve(&dir.0, &threads, "mgr-1");
    assert_eq!(mgr.role, Role::Manager);
    assert_eq!(mgr.parent_name, None);

    let wrk = resolve(&dir.0, &threads, "wrk-1");
    assert_eq!(wrk.role, Role::Worker);
    assert_eq!(wrk.parent_name.as_deref(), Some("Alpha"));

    let moved = resolve(&dir.0, &threads, "moved-1");
    assert_eq!(moved.role, Role::Manager);
    assert_eq!(moved.parent_name, None);

    let aud = resolve(&dir.0, &threads, "aud-1");
    assert_eq!(aud.role, Role::Auditor);
    assert_eq!(aud.parent_name.as_deref(), Some("Alpha"));

    for (id, role) in [("srv-1", Role::Service), ("own-1", Role::Service), ("run-1", Role::Run)] {
        let found = resolve(&dir.0, &threads, id);
        assert_eq!(found.role, role, "{id}");
        assert_eq!(found.parent_name.as_deref(), Some("Alpha"));
    }

    let missing = resolve(&dir.0, &threads, "does-not-exist");
    assert_eq!(missing.role, Role::Unknown);
    assert_eq!(missing.parent_name, None);
}

#[test]
fn parses_skill_metadata_roles_and_respects_10000_char_limit_and_role_isolation() {
    let dir = TempDir::new("skills");
    dir.write(
        "user/mgr-only/SKILL.md",
        "---\nname: mgr-only\ndescription: Manager rules\nmetadata:\n  kind: management\n  roles: \"manager\"\n---\nShort body.\n",
    );
    dir.write(
        "user/shared-mgmt/SKILL.md",
        "---\nname: shared-mgmt\ndescription: Shared rules\nmetadata:\n  kind: management\n  roles: \"manager, service, reviewer\"\n---\nShared body.\n",
    );
    dir.write(
        "user/auditor-only/SKILL.md",
        "---\nname: auditor-only\ndescription: Auditor rules\nmetadata:\n  kind: management\n  roles: \"auditor\"\n---\nAudit body.\n",
    );
    dir.write(
        "user/mgr-oversized/SKILL.md",
        &format!(
            "---\nname: mgr-oversized\ndescription: Huge manager guide\nmetadata:\n  kind: management\n  roles: \"manager, service\"\n---\n{}\n",
            "a".repeat(CLAUDE_HOOK_TEXT_LIMIT + 200)
        ),
    );
    dir.write(
        "user/unlabelled/SKILL.md",
        "---\nname: unlabelled\ndescription: MUST be invoked before editing foo.\n---\nBody.\n",
    );
    let roots = SkillRoots {
        user_skills_dir: Some(dir.0.join("user")),
        project_skills_dirs: Vec::new(),
        installed_plugins_json: None,
        cwd: None,
    };
    let all = load_all(&roots);
    let unlabelled = unlabelled_must_invoke(&all);
    assert_eq!(unlabelled.len(), 1);
    assert_eq!(unlabelled[0].0, "unlabelled");
    assert!(unlabelled[0].1.ends_with("unlabelled/SKILL.md") || unlabelled[0].1.ends_with(r"unlabelled\SKILL.md"));

    // Role filtering (C16): manager gets 3, service gets 2, reviewer gets 1, auditor gets 1, worker gets 0.
    assert_eq!(management_skills_for_role(&all, Role::Manager).len(), 3);
    assert_eq!(management_skills_for_role(&all, Role::Service).len(), 2);
    assert_eq!(management_skills_for_role(&all, Role::Reviewer).len(), 1);
    assert_eq!(management_skills_for_role(&all, Role::Auditor).len(), 1);
    assert!(management_skills_for_role(&all, Role::Worker).is_empty());

    // Inline fits in 10,000 chars and includes the skill's folder; oversized becomes a pointer naming the file.
    let small = render_claude_management_skill(all.get("mgr-only").unwrap());
    assert!(small.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT);
    assert!(small.contains("folder:"));
    assert!(small.contains("mgr-only"));
    assert!(small.contains("Short body."));

    // Multibyte characters count as characters, not bytes, for the 10,000 limit.
    let multibyte = parse_skill(
        &format!(
            "---\nname: mb\nmetadata:\n  kind: management\n  roles: \"manager\"\n---\n{}\n",
            "é".repeat(5000)
        ),
        Path::new("/abs/skills/mb/SKILL.md"),
        "mb",
    )
    .unwrap();
    let mb_rendered = render_claude_management_skill(&multibyte);
    assert!(mb_rendered.len() > CLAUDE_HOOK_TEXT_LIMIT, "byte length exceeds 10,000");
    assert!(mb_rendered.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT, "char count fits");
    assert!(mb_rendered.contains("é"));

    let huge = render_claude_management_skill(all.get("mgr-oversized").unwrap());
    assert!(huge.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT);
    assert!(huge.contains("exceeds the hook text limit"));
    assert!(huge.contains("read "));
    assert!(huge.contains("in full before any other work."));
    assert!(huge.contains("mgr-oversized/SKILL.md"));

    // Current attached copy or already-delivered resume copy is not sent twice (C14).
    let inline_doc = all.get("mgr-only").unwrap();
    let mut delivered = HashSet::new();
    delivered.insert(("mgr-only".to_owned(), inline_doc.hash8.clone()));
    let hooks_resume = build_claude_skill_hooks(Role::Manager, "resume", &all, &[], &delivered);
    assert_eq!(hooks_resume.len(), 2);
    assert!(hooks_resume.iter().all(|h| !h.contains("mgr-only")));

    let attached = vec![("mgr-only".to_owned(), AttachedStatus::Current)];
    let hooks_compact = build_claude_skill_hooks(Role::Manager, "compact", &all, &attached, &HashSet::new());
    assert_eq!(hooks_compact.len(), 2);
    assert!(hooks_compact.iter().all(|h| !h.contains("mgr-only")));
}

#[test]
fn renders_facts_note_warning_and_handles_thread_without_transcript() {
    let dir = TempDir::new("notranscript");
    dir.write(
        "threads.json",
        &json!({
            "threads": [
                { "id": "m1", "name": "Top", "provider": "claude", "openedBy": null, "parent": null, "role": null },
                { "id": "w1", "name": "Sub", "provider": "claude", "openedBy": "m1", "parent": "m1", "role": "worker" },
                { "id": "m2", "name": "Other", "provider": "claude", "openedBy": null, "parent": null, "role": null }
            ]
        })
        .to_string(),
    );
    // Thread without any transcript still answers cleanly.
    let text = call_at(&dir.0, "m1", &json!({}), 1_798_425_600_000, &utc_zero).unwrap();
    assert!(text.contains("Role: manager, at the top level."));
    assert!(text.contains("Compacted 0 times in the last 24 hours"));
    assert!(text.chars().count() <= FACTS_NOTE_LIMIT);

    // Manager can inspect child; sibling manager is refused.
    let child = call_at(
        &dir.0,
        "m1",
        &json!({ "name": "Sub", "hours": 12 }),
        1_798_425_600_000,
        &utc_zero,
    )
    .unwrap();
    assert!(child.contains("Role: worker, listed under \"Top\"."));
    assert!(child.contains("last 12 hours"));
    assert!(call_at(&dir.0, "m1", &json!({ "name": "Other" }), 1_798_425_600_000, &utc_zero).is_err());

    // Warning triggers on >= 10 compactions or >= 40% start.
    let id = resolve(&dir.0, &crate::audit::read_threads(&dir.0).unwrap(), "m1");
    let start = PeriodStart {
        start_tokens: 146_000,
        window_tokens: Some(363_000),
        largest_parts: vec![("skills", 111_000), ("summary", 93_000), ("instructions", 45_000)],
    };
    let note = render_facts(&FactsInput {
        identity: &id,
        is_agy: false,
        hours: 24,
        compaction_count: FREQUENT_COMPACTIONS_24H,
        last_five_ms: &[1_798_425_600_000],
        seeded: true,
        counting_since_ms: None,
        period_start: Some(&start),
        attached_skills: &[],
        unlabelled_must_invoke: &[("pipeline-x".to_owned(), PathBuf::from("/skills/pipeline-x/SKILL.md"))],
        local_offset: &utc_zero,
    });
    assert!(note.contains("146,000 of 363,000 tokens (40%)"));
    assert!(note.contains("skills 111,000 characters, summary 93,000, instructions 45,000"));
    assert!(note.contains(
        "Unlabelled skill pipeline-x (/skills/pipeline-x/SKILL.md): read in full before any work it covers."
    ));
    assert!(note.contains("high context pressure"));
    assert!(note.contains("Work in small steps, save findings as you go"));
    assert!(note.chars().count() <= FACTS_NOTE_LIMIT);

    // Tool description is <= 400 characters.
    let schema = tool();
    let desc = schema["description"].as_str().unwrap();
    assert!(desc.chars().count() <= 400, "tool description too long: {}", desc.len());
    assert_eq!(format_number(146_000), "146,000");
    let threads = crate::audit::read_threads(&dir.0).unwrap();
    assert!(can_query(&threads, "m1", "w1"));
    assert!(!can_query(&threads, "w1", "m1"));
}

#[test]
fn agy_hook_records_checkpoint_and_notes_unavailable_client_fields() {
    let dir = TempDir::new("agy");
    dir.write(
        "threads.json",
        &json!({
            "threads": [
                { "id": "g1", "name": "Gem", "provider": "gemini", "openedBy": null, "parent": null, "role": null }
            ]
        })
        .to_string(),
    );
    let checkpoint = |step: u32| {
        format!("{{\"type\":\"CHECKPOINT\",\"source\":\"SYSTEM\",\"status\":\"DONE\",\"step_index\":{step}}}\n")
    };
    let transcript = dir.write("transcript_full.jsonl", &checkpoint(7));
    let facts = ThreadFacts::new(dir.0.clone());
    let payload = json!({
        "reframe_agy": true,
        "transcript_path": transcript.to_string_lossy(),
    });
    // A checkpoint that was there before the first look is no new compaction, nor is it one after the host restarted.
    assert!(facts.answer_agy("g1", "UserPromptSubmit", &payload, None).is_none());
    dir.write("transcript_full.jsonl", &(checkpoint(7) + &checkpoint(19)));
    let facts = ThreadFacts::new(dir.0.clone());
    let reply = facts
        .answer_agy("g1", "UserPromptSubmit", &payload, Some("Stage note".into()))
        .expect("agy reply on new checkpoint");
    let list = reply["hookSpecificOutput"]["additionalContexts"]
        .as_array()
        .expect("additionalContexts array");
    assert_eq!(list[0], "Stage note");
    let text = list[1].as_str().unwrap();
    assert!(text.contains("Role: manager, at the top level."));
    assert!(text.contains("Start size is not available for this client."));
    assert!(text.contains("This client does not attach skills again after a compaction."));

    // Same checkpoint step does not fire again.
    assert!(facts.answer_agy("g1", "UserPromptSubmit", &payload, None).is_none());

    // Store persisted the compaction.
    let log = store::read(&dir.0, "g1").unwrap();
    assert_eq!(log.compactions.len(), 1);
}

#[test]
fn a_line_longer_than_many_chunks_is_read_whole_between_its_neighbours() {
    let long = "y".repeat(900_000);
    let data = format!("first\r\n{long}\nlast\n");
    let mut seen = Vec::new();
    for_each_line_backward(&mut Cursor::new(data.as_bytes()), u64::MAX, |line| {
        seen.push(String::from_utf8_lossy(line).into_owned());
        true
    })
    .unwrap();
    assert_eq!(seen, ["last".to_owned(), long, "first".to_owned()]);
}

#[test]
fn skill_calls_and_given_texts_are_read_as_the_client_writes_them() {
    let line = |v: serde_json::Value| format!("{v}\n");
    let skill = |name: &str, body: &str| {
        line(
            json!({ "type": "user", "isMeta": true, "sourceToolUseID": "toolu_1", "message": { "role": "user",
            "content": [{ "type": "text", "text": format!("Base directory for this skill: C:\\s\\{name}\n\n{body}") }] } }),
        )
    };
    let log = [
        line(
            json!({ "type": "system", "subtype": "compact_boundary", "compactMetadata": { "preTokens": 300_000 } }),
        ),
        line(json!({ "type": "attachment", "attachment": { "type": "invoked_skills", "skills": [
            { "name": "tools:alpha", "path": "plugin:tools:alpha", "content": "Base directory for this skill: C:\\s\\alpha\n\nold" }] },
            "rendered": [{ "content": "The following skills were invoked" }] })),
        line(json!({ "type": "attachment", "attachment": { "type": "hook_additional_context", "hookEvent": "SessionStart",
            "content": ["[Reframe: management skill worker (0a1b2c3d) \u{2014} folder: C:/s/worker]\nText."] },
            "rendered": [{ "content": "<system-reminder>" }] })),
        // Two skills called at once: each text names its own folder.
        skill("alpha", "new"),
        skill("beta", "body"),
        // Text that only quotes such a line is not a skill.
        line(json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result",
            "tool_use_id": "t", "content": "Base directory for this skill: C:\\s\\gamma" }] } })),
    ]
    .concat();
    let snap = inspect_claude_reader(&mut Cursor::new(log.as_bytes()), TAIL_READ_LIMIT);
    let names: Vec<&str> = snap.attached_skills.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["alpha", "beta"]);
    assert!(snap.attached_skills[0].1.ends_with("new"));
    assert!(snap
        .delivered_in_period
        .contains(&("worker".to_owned(), "0a1b2c3d".to_owned())));
}

#[test]
fn a_compaction_the_hook_recorded_is_not_counted_again_from_the_transcript() {
    let dir = TempDir::new("dedup");
    store::record_compaction(&dir.0, "t1", 1_798_425_600_000, None).unwrap();
    let log = store::apply_seed(&dir.0, "t1", &[1_798_425_000_000, 1_798_425_601_900], 1_798_425_602_000).unwrap();
    assert_eq!(log.compactions, [1_798_425_000_000, 1_798_425_600_000]);
}

#[test]
fn a_moved_thread_is_told_once_with_its_next_prompt() {
    let dir = TempDir::new("moved");
    let place = |parent: serde_json::Value| {
        dir.write(
            "threads.json",
            &json!({ "threads": [
                { "id": "m1", "name": "Top", "provider": "claude", "openedBy": null, "parent": null },
                { "id": "m2", "name": "Other", "provider": "claude", "openedBy": null, "parent": null },
                { "id": "s1", "name": "Index", "provider": "claude", "openedBy": "m1", "parent": parent },
            ] })
            .to_string(),
        );
    };
    let facts = ThreadFacts::new(dir.0.clone());
    place(json!("m1"));
    assert!(facts.moved("s1").is_none(), "nothing at the first look");
    place(serde_json::Value::Null);
    let up = facts.moved("s1").unwrap();
    assert!(up.contains("Before: service thread, listed under \"Top\". Now: manager, at the top level."));
    assert!(up.contains("request_audit"));
    assert!(facts.moved("s1").is_none(), "told once");
    place(json!("m2"));
    let down = ThreadFacts::new(dir.0.clone())
        .moved("s1")
        .expect("also after the host restarted");
    assert!(down.contains("Before: manager, at the top level. Now: service thread, listed under \"Other\"."));
    assert!(down.contains("You don't run audits or deploy"));
    assert!(facts.moved("unknown").is_none());
}
