use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::json;

use super::format::{
    format_number, render_claude_management_skill, render_facts, render_management_skill_pointers, render_moved,
    FactsInput, CLAUDE_HOOK_TEXT_LIMIT, FACTS_NOTE_LIMIT, FREQUENT_COMPACTIONS_24H,
};
use super::role::{can_query, resolve, Role};
use super::skills::{
    compare_attached, find_doc, load_all, management_skills_for_role, parse_skill, unlabelled_must_invoke,
    AttachedStatus, SkillDoc, SkillRoots,
};
use super::store;
use super::transcript::{
    for_each_line_backward, inspect_claude_reader, seed_agy_compactions, seed_claude_compactions, ClaudeSnapshot,
    PeriodStart, Seed, SkillCopy, TAIL_READ_LIMIT,
};
use super::{call_at, tool, Scene, ThreadFacts, SKILL_HOOK_SLOTS};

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
    let all = seed_claude_compactions(&main, u64::MAX, 0);
    assert_eq!(all.times.len(), 3, "sidechain boundary must be excluded");
    assert!(all.times[0] < all.times[1] && all.times[1] < all.times[2]);
    assert!(all.complete);

    // The transcript alone uses the limit up: what is known goes back to its oldest compaction only.
    let part = seed_claude_compactions(&main, 300, 0);
    assert_eq!((part.times.len(), part.complete), (1, false));
    assert_eq!(part.since, Some(all.times[2]));
    // A compaction before the time that is kept ends the search.
    let recent = seed_claude_compactions(&main, u64::MAX, all.times[1]);
    assert_eq!((recent.times.as_slice(), recent.complete), (&all.times[1..], true));
    let missing = seed_claude_compactions(&dir.0.join("none.jsonl"), u64::MAX, 0);
    assert!(!missing.complete);
    // A history that is there and cannot be read leaves the count open; without one it is whole.
    let boundary =
        r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T02:00:00Z","compactMetadata":{}}"#;
    let shut = dir.write("sess-2.jsonl", &format!("{boundary}\n"));
    assert!(seed_claude_compactions(&shut, u64::MAX, 0).complete);
    std::fs::create_dir_all(dir.0.join("sess-2/history/history.jsonl")).unwrap();
    let seed = seed_claude_compactions(&shut, u64::MAX, 0);
    assert_eq!((seed.times.len(), seed.complete), (1, false));
}

#[test]
fn an_agy_compaction_without_a_time_leaves_the_count_open() {
    let dir = TempDir::new("agyseed");
    let timed = r#"{"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","timestamp":"2026-12-28T02:00:00Z"}"#;
    let untimed = r#"{"type":"CHECKPOINT","source":"SYSTEM","status":"DONE"}"#;
    let file = dir.write("a.jsonl", &format!("{timed}\n"));
    assert!(seed_agy_compactions(&file, u64::MAX, 0).complete);
    let file = dir.write("b.jsonl", &format!("{timed}\n{untimed}\n"));
    let seed = seed_agy_compactions(&file, u64::MAX, 0);
    assert_eq!((seed.times.len(), seed.complete, seed.since), (1, false, None));
}

#[test]
fn an_incomplete_count_says_so_and_is_read_again() {
    let dir = TempDir::new("partial");
    let (now, hour) = (1_798_425_600_000, 3_600_000);
    store::record_compaction(&dir.0, "t1", now, None).unwrap();
    let part = Seed {
        times: vec![now - 5 * hour],
        complete: false,
        since: Some(now - 5 * hour),
    };
    let log = store::apply_seed(&dir.0, "t1", &part, now).unwrap();
    assert!(!log.seeded);
    let scene = scene(&dir.0, "t1", Vec::new());
    let note = scene.facts(&log, None, true, 24, now, &utc_zero);
    assert!(note.contains("Compacted 2 times in the last 24 hours"), "{note}");
    assert!(
        note.contains("(counted only for the last 5 hours; earlier ones are not known yet)"),
        "{note}"
    );
    assert!(!scene
        .facts(&log, None, true, 4, now, &utc_zero)
        .contains("counted only"));
    assert!(
        store::record_compaction(&dir.0, "t1", now + hour, None).unwrap().1,
        "read again"
    );
    let whole = Seed { complete: true, ..part };
    assert!(store::apply_seed(&dir.0, "t1", &whole, now).unwrap().seeded);
}

/// Another process changes the same thread's file: here through a second handle on the lock, held for a while.
#[test]
fn a_change_waits_for_another_process() {
    let dir = TempDir::new("lock");
    store::record_compaction(&dir.0, "t1", 1_798_425_600_000, None).unwrap();
    let held = store::exclusive(&dir.0).unwrap();
    let profile = dir.0.clone();
    let other = std::thread::spawn(move || store::record_compaction(&profile, "t1", 1_798_425_700_000, None).unwrap());
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!other.is_finished());
    drop(held);
    assert_eq!(other.join().unwrap().0.compactions.len(), 2);
}

/// A scene with these skills, for a manager.
fn scene(profile: &Path, id: &str, docs: Vec<SkillDoc>) -> Scene {
    let threads = [json!({ "id": id, "name": "Top", "provider": "claude", "openedBy": null, "parent": null })];
    Scene {
        profile: profile.to_path_buf(),
        id: id.to_owned(),
        is_agy: false,
        identity: resolve(profile, &threads, id),
        cwd: None,
        opened: Default::default(),
        skills: docs.into_iter().map(|d| (d.name.to_ascii_lowercase(), d)).collect(),
        held: Default::default(),
    }
}

fn management(name: &str, body: &str) -> SkillDoc {
    let raw = format!("---\nname: {name}\nmetadata:\n  kind: management\n  roles: \"manager\"\n---\n{body}\n");
    parse_skill(&raw, Path::new(&format!("C:/s/{name}/SKILL.md")), name).unwrap()
}

fn copy(name: &str, body: &str) -> SkillCopy {
    SkillCopy {
        name: name.to_owned(),
        named: true,
        folder: Some(format!("C:\\s\\{name}")),
        content: format!("Base directory for this skill: C:\\s\\{name}\n\n{body}"),
    }
}

/// The hook of a compaction runs before the client's new copies are certain: only the old ones can be on disk.
#[test]
fn an_earlier_copy_is_checked_again_after_a_compaction() {
    let dir = TempDir::new("unconfirmed");
    let scene = scene(
        &dir.0,
        "m1",
        vec![management("alpha", "Rules."), management("beta", "New rules.")],
    );
    let old = ClaudeSnapshot {
        skills: vec![copy("alpha", "Rules."), copy("beta", "Old rules.")],
        ..ClaudeSnapshot::default()
    };
    let after_boundary = ClaudeSnapshot {
        skills_before: old.skills.clone(),
        ..ClaudeSnapshot::default()
    };
    for snapshot in [&old, &after_boundary] {
        let hooks = scene.claude_skill_hooks("compact", snapshot);
        assert_eq!(hooks.len(), 2);
        assert!(hooks[0].starts_with("[Reframe: management skill beta") && hooks[0].contains("New rules."));
        assert!(hooks[1].contains("normally attaches again") && hooks[1].contains("C:/s/alpha/SKILL.md"));
        assert!(!hooks[1].contains("beta"));
    }
    // Once the period is under way, a current copy counts and one of the period before does not.
    assert_eq!(scene.claude_skill_hooks("resume", &old).len(), 1);
    assert_eq!(scene.claude_skill_hooks("resume", &after_boundary).len(), 2);
}

/// A project's own pipeline skill goes to the threads that work on it; the others are only told its file.
#[test]
fn a_projects_skill_is_given_only_where_the_thread_works_on_it() {
    let dir = TempDir::new("projects");
    let raw = "---\nname: atlas-pipeline\nmetadata:\n  kind: management\n  roles: \"manager\"\n  projects: \"D:/projects/atlas, D:/projects/maps\"\n---\nAtlas rules.\n";
    let skill = || parse_skill(raw, Path::new("C:/s/atlas-pipeline/SKILL.md"), "x").unwrap();
    let projects = |written: &str| {
        let raw = raw.replace("\"D:/projects/atlas, D:/projects/maps\"", written);
        let skill = parse_skill(&raw, Path::new("C:/s/a/SKILL.md"), "x").unwrap();
        let paths = |list: Vec<PathBuf>| {
            list.iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        skill.projects.map(paths).unwrap()
    };
    for written in [
        "\"D:/projects/atlas, D:/projects/maps\"",
        "\n    - D:/projects/atlas\n    - D:/projects/maps",
        "\n  - D:/projects/atlas\n  - D:/projects/maps\n  version: 1",
        "[D:/projects/atlas, 'D:/projects/maps']",
    ] {
        assert_eq!(
            projects(written),
            ["D:/projects/atlas", "D:/projects/maps"],
            "{written}"
        );
    }
    assert_eq!(projects("[\"D:/a, b\", D:/c]"), ["D:/a, b", "D:/c"]);
    // A field that says nothing readable is not a skill for every project.
    assert!(projects("").is_empty());
    assert!(management("alpha", "Rules.").applies_in(None));
    let unread = parse_skill(
        &raw.replace("\"D:/projects/atlas, D:/projects/maps\"", ""),
        Path::new("C:/s/a/SKILL.md"),
        "x",
    );
    assert!(!unread.unwrap().applies_in(Some(Path::new("D:/projects/atlas"))));
    let unlabelled = "---\nname: zeta\ndescription: MUST be invoked before maps.\n---\nZeta.\n";
    let unlabelled = || parse_skill(unlabelled, Path::new("C:/s/zeta/SKILL.md"), "x").unwrap();
    let opened = ClaudeSnapshot {
        skills: vec![copy("atlas-pipeline", "Old rules.")],
        ..ClaudeSnapshot::default()
    };
    let before = ClaudeSnapshot {
        skills_before: opened.skills.clone(),
        ..ClaudeSnapshot::default()
    };
    // A skill of the same name in another folder, which is not there any more.
    let mut gone = opened.clone();
    gone.skills[0].folder = Some("C:\\gone\\atlas-pipeline".to_owned());
    let nothing = ClaudeSnapshot::default();
    for (folder, snapshot, given) in [
        ("D:\\projects\\other", &nothing, false),
        ("D:\\projects\\other", &gone, false),
        ("D:/projects/atlas/../other", &nothing, false),
        ("D:/projects/./other/../atlas/tools", &nothing, true),
        ("D:\\projects\\atlas-old", &nothing, false),
        ("D:\\Projects\\Atlas\\tools", &nothing, true),
        ("D:\\projects\\maps", &nothing, true),
        ("D:\\projects\\other", &opened, true),
        ("D:\\projects\\other", &before, true),
    ] {
        let mut scene = scene(&dir.0, "m1", vec![management("alpha", "Rules."), skill(), unlabelled()]);
        scene.cwd = Some(PathBuf::from(folder));
        scene.note_opened(snapshot);
        let hooks = scene.claude_skill_hooks("compact", snapshot);
        assert_eq!(hooks.iter().any(|h| h.contains("Atlas rules.")), given, "{folder}");
        assert!(hooks.iter().any(|h| h.contains("management skill alpha")));
        let log = store::ThreadLog::default();
        let note = scene.facts(&log, Some(snapshot), true, 24, 1_798_425_600_000, &utc_zero);
        let named = if given {
            "before any work they cover:\n- zeta (unlabelled): C:/s/zeta/SKILL.md]"
        } else {
            "before any work they cover:\n- atlas-pipeline: C:/s/atlas-pipeline/SKILL.md\n- zeta (unlabelled): C:/s/zeta/SKILL.md]"
        };
        assert!(note.contains(named), "{note}");
        // The client drops copies that take too much room: what the thread opened is kept.
        let kept = Scene::new(&dir.0, "m1", false, Some("D:\\projects\\other"));
        let was_opened = [&opened, &before].iter().any(|s| std::ptr::eq(*s, snapshot));
        assert_eq!(kept.opened.contains(&skill().identity()), was_opened);
    }
    // Another skill of that name was not opened.
    let other = parse_skill(
        raw,
        Path::new("D:/projects/other/.claude/skills/atlas-pipeline/SKILL.md"),
        "x",
    )
    .unwrap();
    let mut scene = scene(&dir.0, "m1", vec![other]);
    scene.opened = store::read(&dir.0, "m1").unwrap().project_skills;
    assert!(scene.opened.len() == 1 && scene.management().is_empty());
}

#[test]
fn many_or_long_named_skills_never_cut_the_facts() {
    let dir = TempDir::new("overflow");
    let long = "n".repeat(150);
    let mut docs: Vec<SkillDoc> = (0..70).map(|i| management(&format!("m{i:02}-{long}"), "x")).collect();
    docs.extend((0..70).map(|i| {
        let raw = format!("---\nname: u{i:02}-{long}\ndescription: MUST be invoked first.\n---\nBody.\n");
        parse_skill(&raw, Path::new(&format!("C:/s/u{i:02}/SKILL.md")), "u").unwrap()
    }));
    let copies = docs.iter().map(|d| copy(&d.name, "old")).collect();
    let scene = scene(&dir.0, "m1", docs);
    let snapshot = ClaudeSnapshot {
        period_start: Some(PeriodStart {
            start_tokens: 146_000,
            compacts_at: Some(363_000),
            compacts_within: None,
            before_at: None,
            largest_parts: vec![
                ("skills", 111_000),
                ("summary", 93_000),
                ("instructions", 45_000),
                ("tool list", 9_000),
            ],
        }),
        skills: copies,
        ..ClaudeSnapshot::default()
    };
    let now = 1_798_425_600_000;
    let log = store::ThreadLog {
        compactions: (0..40).map(|i| now - i * 60_000).collect(),
        seeded: true,
        ..store::ThreadLog::default()
    };
    let note = scene.facts(&log, Some(&snapshot), true, 24, now, &utc_zero);
    assert!(note.chars().count() <= FACTS_NOTE_LIMIT, "{}", note.chars().count());
    assert!(note.contains("Compacted 40 times") && note.contains("40% of the 363,000"));
    assert!(note.contains("before the first work in their field") && note.contains("high context pressure"));
    let file = store::skill_list_path(&dir.0, "m1");
    assert!(note.contains("more: read the whole list in ") && note.contains("m1-skills.md"));
    let list = std::fs::read_to_string(&file).unwrap();
    assert!(list.contains("u69-") && list.contains("m69-"));
    // The names cut from the note's groups are all in the file, with their state.
    assert!(
        note.contains("Every one with its state: ") && note.contains("(not confirmed yet)"),
        "{note}"
    );
    assert_eq!(
        list.matches(": outdated (not confirmed that it was attached again)")
            .count(),
        140
    );

    let hooks = scene.claude_skill_hooks("startup", &ClaudeSnapshot::default());
    assert_eq!(hooks.len(), SKILL_HOOK_SLOTS);
    assert!(hooks.iter().all(|h| h.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT));
    assert!(hooks[SKILL_HOOK_SLOTS - 1].contains("m1-skills.md"));
    let skills = scene.management();
    assert!(
        render_management_skill_pointers(&skills, 1_500, "C:/p/list.md")
            .chars()
            .count()
            <= 1_500
    );
}

#[test]
fn plugin_skills_keep_their_own_names_and_apply_in_their_project_only() {
    let dir = TempDir::new("plugins");
    let skill = |body: &str| format!("---\nname: review\ndescription: d\n---\n{body}\n");
    dir.write("one/skills/review/SKILL.md", &skill("One."));
    dir.write("two/skills/review/SKILL.md", &skill("Two."));
    dir.write("user/review/SKILL.md", &skill("User."));
    let at = |p: &str| dir.0.join(p).to_string_lossy().into_owned();
    let plugins = dir.write(
        "plugins.json",
        &json!({ "plugins": {
            "one@market": [{ "scope": "user", "installPath": at("one") }],
            "two@market": [{ "scope": "local", "projectPath": at("app"), "installPath": at("two") }],
        } })
        .to_string(),
    );
    let load = |cwd: &str| {
        load_all(&SkillRoots {
            user_skills_dir: Some(dir.0.join("user")),
            project_skills_dirs: Vec::new(),
            installed_plugins_json: Some(plugins.clone()),
            cwd: Some(dir.0.join(cwd)),
        })
    };
    let names = |all: &HashMap<String, SkillDoc>| {
        let mut names: Vec<String> = all.values().map(|d| d.name.clone()).collect();
        names.sort();
        names
    };
    assert_eq!(names(&load("app/src")), ["one:review", "review", "two:review"]);
    assert_eq!(names(&load("app")), ["one:review", "review", "two:review"]);
    // A folder whose name only begins the same is another project.
    assert_eq!(names(&load("app-old")), ["one:review", "review"]);

    let all = load("app");
    let mut called = copy("review", "Two.");
    called.named = false;
    called.folder = Some(at("two/skills/review"));
    assert_eq!(find_doc(&called, &all).unwrap().name, "two:review");
    called.folder = Some(at("gone/review"));
    assert!(find_doc(&called, &all).is_none(), "several could be meant");
    called.named = true;
    assert_eq!(find_doc(&called, &all).unwrap().name, "review");
}

#[test]
fn the_room_a_thread_has_comes_from_its_latest_automatic_compaction() {
    let boundary = |trigger: &str, tokens: u64| {
        json!({ "type": "system", "subtype": "compact_boundary",
            "compactMetadata": { "trigger": trigger, "preTokens": tokens } })
        .to_string()
    };
    let used =
        |tokens: u64| json!({ "type": "assistant", "message": { "usage": { "input_tokens": tokens } } }).to_string();
    let start = |lines: &[String]| {
        let text = lines.join("\n") + "\n";
        let start = inspect_claude_reader(&mut Cursor::new(text.as_bytes()), TAIL_READ_LIMIT)
            .period_start
            .unwrap();
        (start.start_tokens, start.compacts_at, start.before_at)
    };
    let (small, large) = (boundary("auto", 200_000), boundary("auto", 500_000));
    let asked = boundary("manual", 120_000);
    let begun = used(100_000);
    // Ended by the client itself: that is the room it had, whatever it had before.
    assert_eq!(
        start(&[small.clone(), begun.clone(), large.clone()]),
        (100_000, Some(500_000), Some(200_000))
    );
    // Ended by somebody's command, or still going on: the model may have changed since the one before.
    assert_eq!(start(&[small.clone(), begun.clone(), asked.clone()]).1, None);
    assert_eq!(start(&[small.clone(), begun.clone()]), (100_000, None, Some(200_000)));
    assert_eq!(start(&[small.clone(), begun.clone(), used(400_000)]).1, None);
    assert_eq!(start(&[small.clone(), begun.clone(), used(180_000)]).1, None);
    // The client compacts a thread left alone for an hour too, whatever room it has.
    let at = |line: &str, time: &str| {
        let mut line: serde_json::Value = serde_json::from_str(line).unwrap();
        line["timestamp"] = json!(format!("2026-12-28T{time}:00Z"));
        line.to_string()
    };
    let answered = at(&begun, "01:00");
    assert_eq!(start(&[small.clone(), answered.clone(), at(&large, "01:54")]).1, None);
    assert_eq!(
        start(&[small.clone(), answered.clone(), at(&large, "01:20")]).1,
        Some(500_000)
    );
    assert_eq!(
        start(&[answered, at(&small, "01:54"), begun.clone()]),
        (100_000, None, None)
    );
    assert_eq!(start(&[asked, begun.clone()]), (100_000, None, None));

    // Without the room there is neither a share nor the warning about it.
    let dir = TempDir::new("room-unknown");
    let text = format!("{small}\n{begun}\n");
    let snapshot = inspect_claude_reader(&mut Cursor::new(text.as_bytes()), TAIL_READ_LIMIT);
    let note = scene(&dir.0, "m1", Vec::new()).facts(
        &store::ThreadLog::default(),
        Some(&snapshot),
        true,
        24,
        1_798_425_600_000,
        &utc_zero,
    );
    assert!(
        note.contains("is not known yet (the time before: at 200,000)"),
        "{note}"
    );
    assert!(!note.contains('%') && !note.contains("high context pressure"), "{note}");
}

#[test]
fn transcript_inspection_reads_previous_start_size_and_parts() {
    let log = concat!(
        r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T01:00:00Z","compactMetadata":{"trigger":"auto","preTokens":363000,"postTokens":12000}}"#,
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
        r#"{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-28T02:00:00Z","compactMetadata":{"trigger":"auto","preTokens":320000,"postTokens":9000}}"#,
        "\n",
    );
    let snap = inspect_claude_reader(&mut Cursor::new(log.as_bytes()), TAIL_READ_LIMIT);
    let start = snap.period_start.as_ref().expect("previous period start");
    assert_eq!(start.start_tokens, 146_000);
    assert_eq!((start.compacts_at, start.before_at), (Some(320_000), Some(363_000)));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "skills"));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "instructions"));
    assert!(start.largest_parts.iter().any(|(k, _)| *k == "summary"));
    assert!(snap.skills.is_empty(), "nothing is attached since the newest boundary");
    let expected = snap.expected_after_compaction();
    assert_eq!(expected.len(), 1);
    assert_eq!(expected[0].name, "alpha");
}

/// The note is made before the client writes the compaction down; its PreCompact hook said why it compacts.
#[test]
fn a_compaction_the_client_announced_as_its_own_gives_the_share() {
    let dir = TempDir::new("announced");
    let boundary = json!({ "type": "system", "subtype": "compact_boundary", "compactMetadata": { "trigger": "manual", "preTokens": 90_000 } });
    let used = |tokens: u64, at: Option<&str>| json!({ "type": "assistant", "timestamp": at, "message": { "usage": { "input_tokens": tokens } } });
    let facts = ThreadFacts::new(dir.0.clone());
    let note = |id: &str, announced: Option<serde_json::Value>, last: serde_json::Value| {
        let text = format!("{boundary}\n{}\n{last}\n", used(100_000, None));
        let transcript = dir.write(&format!("{id}.jsonl"), &text);
        if let Some(payload) = announced {
            facts.compacting(id, &payload);
        }
        let payload =
            json!({ "source": "compact", "reframe_part": "facts", "transcript_path": transcript.to_string_lossy() });
        let answer = facts.answer_claude(id, &payload).unwrap();
        answer["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let auto = || Some(json!({ "trigger": "auto" }));
    let last = || used(250_000, None);
    let share = "100,000 tokens, at most 40% of its room (it held at least 250,000 when it compacted by itself)";
    let own = note("own", auto(), last());
    // What came after the last answer is not counted yet: 38% if that was 10,000 tokens.
    assert!(own.contains(share) && !own.contains("high context pressure"), "{own}");
    // Too much even with the most there can have been.
    let sure = note("sure", auto(), used(200_000, None));
    assert!(
        sure.contains("at most 50%") && sure.contains("a start with at least 47%"),
        "{sure}"
    );
    let result = json!({ "type": "user", "message": { "role": "user", "content": "x".repeat(60_000) } });
    let mut text = format!("{}\n{result}\n", used(200_000, None));
    text.insert_str(0, &format!("{boundary}\n{}\n", used(100_000, None)));
    let mut snapshot = inspect_claude_reader(&mut Cursor::new(text.as_bytes()), TAIL_READ_LIMIT);
    snapshot.compacted_by_itself(0);
    let (least, most) = snapshot.period_start.unwrap().compacts_within.unwrap();
    assert!(least == 200_000 && (270_000..271_000).contains(&most), "{most}");
    for (id, announced, last) in [
        ("asked", Some(json!({ "trigger": "manual" })), last()),
        ("unannounced", None, last()),
        ("subagent", Some(json!({ "trigger": "auto", "agent_id": "a1" })), last()),
        ("left-alone", auto(), used(250_000, Some("2026-01-01T00:00:00Z"))),
    ] {
        let note = note(id, announced, last);
        assert!(
            note.contains("is not known") && !note.contains("high context pressure"),
            "{id}: {note}"
        );
    }
}

/// What the client is seen to have attached is told apart from what it normally does.
#[test]
fn a_skill_is_said_to_be_attached_again_only_once_it_is_seen() {
    let dir = TempDir::new("confirmed");
    let boundary = json!({ "type": "system", "subtype": "compact_boundary", "compactMetadata": { "trigger": "auto", "preTokens": 300_000 } });
    let attached = |names: &[&str]| {
        let skills: Vec<_> = names
            .iter()
            .map(|n| json!({ "name": n, "content": format!("Base directory for this skill: C:/s/{n}\n\nRules.") }))
            .collect();
        json!({ "type": "attachment", "attachment": { "type": "invoked_skills", "skills": skills } })
    };
    let used = json!({ "type": "assistant", "message": { "usage": { "input_tokens": 90_000 } } });
    let scene = scene(
        &dir.0,
        "m1",
        vec![management("alpha", "Rules."), management("beta", "Rules.")],
    );
    let note = |lines: &[&serde_json::Value]| {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let snapshot = inspect_claude_reader(&mut Cursor::new(text.as_bytes()), TAIL_READ_LIMIT);
        let log = store::ThreadLog::default();
        scene.facts(&log, Some(&snapshot), true, 24, 1_798_425_600_000, &utc_zero)
    };
    let (sure, unsure) = (
        "Skills attached again or opened since \u{2014} current: ",
        "normally attaches again (not confirmed yet) \u{2014} current: ",
    );
    let (both, one) = (attached(&["alpha", "beta"]), attached(&["alpha"]));
    // The hook ran before the client wrote the compaction down.
    let before = note(&[&boundary, &both, &used]);
    assert!(
        before.contains(&format!("{unsure}alpha, beta.")) && !before.contains(sure),
        "{before}"
    );
    let part = note(&[&boundary, &both, &used, &boundary, &one]);
    assert!(
        part.contains(&format!("{sure}alpha.")) && part.contains(&format!("{unsure}beta.")),
        "{part}"
    );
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
    assert!(
        !huge.starts_with("[Reframe: management skill "),
        "must not pass for the text itself"
    );
    assert!(huge.contains("read "));
    assert!(huge.contains("in full before any other work."));
    assert!(huge.contains("mgr-oversized/SKILL.md"));

    // Current attached copy or already-delivered resume copy is not sent twice (C14).
    let inline_doc = all.get("mgr-only").unwrap();
    let mut delivered = HashSet::new();
    delivered.insert(("mgr-only".to_owned(), inline_doc.hash8.clone()));
    let mut scene = scene(&dir.0, "m1", Vec::new());
    scene.skills = all.clone();
    let given = ClaudeSnapshot {
        delivered_in_period: delivered,
        ..ClaudeSnapshot::default()
    };
    let hooks_resume = scene.claude_skill_hooks("resume", &given);
    assert_eq!(hooks_resume.len(), 2);
    assert!(hooks_resume.iter().all(|h| !h.contains("mgr-only")));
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
    assert!(text.contains("counted only since this minute"), "{text}");
    assert!(text.chars().count() <= FACTS_NOTE_LIMIT);
    assert!(text.contains("By this manager itself: 0 lines of code"), "{text}");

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
    assert!(!child.contains("committed in"), "{child}");
    assert!(call_at(&dir.0, "m1", &json!({ "name": "Other" }), 1_798_425_600_000, &utc_zero).is_err());

    // Warning triggers on >= 10 compactions or >= 40% start.
    let id = resolve(&dir.0, &crate::audit::read_threads(&dir.0).unwrap(), "m1");
    let start = PeriodStart {
        start_tokens: 146_000,
        compacts_at: Some(363_000),
        compacts_within: None,
        before_at: None,
        largest_parts: vec![("skills", 111_000), ("summary", 93_000), ("instructions", 45_000)],
    };
    let note = render_facts(&FactsInput {
        identity: &id,
        is_agy: false,
        hours: 24,
        compaction_count: FREQUENT_COMPACTIONS_24H,
        last_five_ms: &[1_798_425_600_000],
        now_ms: 1_798_425_600_000,
        counted_since_ms: None,
        period_start: Some(&start),
        at_compaction: true,
        skills: &[],
        unconfirmed: &[],
        read_first: &[("pipeline-x".to_owned(), PathBuf::from("/skills/pipeline-x/SKILL.md"))],
        list_file: "C:/p/m1-skills.md",
        local_offset: &utc_zero,
    });
    assert!(note.contains("146,000 tokens, 40% of the 363,000 it held when it compacted by itself"));
    assert!(note.contains("skills 111,000 characters, summary 93,000, instructions 45,000"));
    assert!(
        note.contains("skills to read in full before any work they cover:\n- pipeline-x: /skills/pipeline-x/SKILL.md]")
    );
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
    let names: Vec<&str> = snap.skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["tools:alpha", "beta"]);
    assert!(snap.skills[0].content.ends_with("new"));
    assert!(snap
        .delivered_in_period
        .contains(&("worker".to_owned(), "0a1b2c3d".to_owned())));
}

#[test]
fn a_compaction_the_hook_recorded_is_not_counted_again_from_the_transcript() {
    let dir = TempDir::new("dedup");
    store::record_compaction(&dir.0, "t1", 1_798_425_600_000, None).unwrap();
    let seed = Seed {
        times: vec![1_798_425_000_000, 1_798_425_601_900],
        complete: true,
        since: None,
    };
    let log = store::apply_seed(&dir.0, "t1", &seed, 1_798_425_602_000).unwrap();
    assert_eq!(log.compactions, [1_798_425_000_000, 1_798_425_600_000]);
}

/// A thread that gets a new role is given the texts it does not have, within the room its prompt's hook has.
#[test]
fn a_move_gives_the_texts_the_thread_lacks_and_files_for_the_rest() {
    let small = management("alpha", "Rules.");
    let large = management("beta", &"b".repeat(8_000));
    let before = store::Listed {
        parent: None,
        parent_name: None,
        role: "service thread".to_owned(),
    };
    let dir = TempDir::new("room");
    let now = scene(&dir.0, "m1", Vec::new()).identity;
    let render = |room| render_moved(&before, &now, "Top", &[&small, &large], room, "C:/p/list.md");
    let whole = render(Some(CLAUDE_HOOK_TEXT_LIMIT * 2));
    assert!(whole.contains("Rules.") && whole.contains(&"b".repeat(8_000)));
    let part = render(Some(CLAUDE_HOOK_TEXT_LIMIT - 800));
    assert!(part.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT - 800);
    assert!(part.contains("Rules.") && !part.contains("bbbb") && part.contains("C:/s/beta/SKILL.md"));
    let files = render(None);
    assert!(!files.contains("Rules.") && files.contains("C:/s/alpha/SKILL.md"));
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
    assert!(facts.moved("s1", 9_000).is_none(), "nothing at the first look");
    place(serde_json::Value::Null);
    let up = facts.moved("s1", 9_000).unwrap();
    assert!(up.contains("Before: service thread, listed under \"Top\". Now: manager, at the top level."));
    assert!(up.contains("request_audit"));
    assert!(facts.moved("s1", 9_000).is_none(), "told once");
    place(json!("m2"));
    let down = ThreadFacts::new(dir.0.clone())
        .moved("s1", 9_000)
        .expect("also after the host restarted");
    assert!(down.contains("Before: manager, at the top level. Now: service thread, listed under \"Other\"."));
    assert!(down.contains("You don't run audits or deploy"));
    assert!(facts.moved("unknown", 9_000).is_none());
}
