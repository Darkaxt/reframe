//! Synthetic files only. Preview rendering needs the packaged worker, so documents are checked after integration.
use super::*;
use crate::{permissions::Policy, Provider};
use std::{
    io::{self, Cursor},
    process::Command,
    sync::{atomic::Ordering, Arc},
};
mod archive_test;

const PNG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10, 0, 255];

fn session(base: &Path) -> Session {
    let path = base.join(format!("{}.jsonl", Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    Session::open(base, &path, false, provider, Arc::default()).unwrap()
}
fn put(s: &Session, bytes: &[u8], mime: Option<&str>) -> Result<SavedResource, String> {
    save_stream(s, bytes, mime, "docs")
}
fn text_binding() -> Binding {
    Binding::new("txt", false, READ, &["docs"]).unwrap()
}
/// Short, unaligned reads, then an action once the data is exhausted.
struct Feed<F: FnMut() -> io::Result<usize>>(Cursor<Vec<u8>>, F);
impl<F: FnMut() -> io::Result<usize>> Read for Feed<F> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let max = out.len().min(4093);
        match self.0.read(&mut out[..max])? {
            0 => (self.1)(),
            count => Ok(count),
        }
    }
}
/// Follows the continuation tokens and returns the joined text.
fn pages(s: &Session, saved: &SavedResource) -> String {
    let (mut token, mut text) = (format!("{}{BYTE}0", saved.token), String::new());
    loop {
        let page = read(s, &json!({"file_path":token})).unwrap().unwrap();
        assert!(page.to_string().len() < 56_000);
        let (status, exact) = page.as_str().unwrap().split_once('\n').unwrap();
        text.push_str(exact);
        match status.split_once("file_path=") {
            Some((_, next)) => {
                assert!(!exact.is_empty());
                token = next.split_once(". ").unwrap().0.to_owned();
            }
            None => return text,
        }
    }
}
// Junctions need no special privilege, unlike symbolic links.
fn junction(link: &Path, target: &Path) {
    let made = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .args([link, target])
        .output()
        .unwrap();
    assert!(made.status.success());
}
fn view(s: &Session, saved: &SavedResource) -> Result<Value, String> {
    read(s, &json!({"file_path":saved.token})).unwrap()
}
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn unknown_binary_keeps_exact_bytes_and_is_described_not_decoded() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let bytes: Vec<u8> = (0..=255).chain([13, 10, 0]).collect();
    let saved = put(&s, &bytes, None).unwrap();
    assert_eq!(fs::read(&saved.path).unwrap(), bytes);
    assert!(!saved.path.to_str().unwrap().starts_with(r"\\?\"));
    let shown = view(&s, &saved).unwrap();
    assert!(shown.as_str().unwrap().contains(saved.path.to_str().unwrap()));
    let empty = put(&s, b"", Some("text/plain")).unwrap();
    assert_eq!(fs::read(&empty.path).unwrap(), b"");
    assert!(view(&s, &empty).is_ok());
}

#[test]
fn server_mime_cannot_choose_the_name_or_directory() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let dir = base.path().join("tool-results").join(s.history.id.to_string());
    for (mime, ext) in [
        (" IMAGE/PNG ; charset=x", "png"),
        ("text/markdown;a=b", "md"),
        ("application/x-msdownload", "bin"),
        ("image/../../evil.exe", "bin"),
        ("text/plain\\..\\x.cmd", "bin"),
        ("exe", "bin"),
        ("", "bin"),
    ] {
        let saved = put(&s, b"x", Some(mime)).unwrap();
        assert_eq!(saved.path.parent().unwrap(), dir);
        let id = saved.token.strip_prefix("mcp-result:").unwrap();
        assert_eq!(saved.path.file_name().unwrap().to_str().unwrap(), format!("{id}.{ext}"));
    }
}

#[test]
fn text_and_images_use_ordinary_read_without_granting_edits() {
    let base = tempfile::tempdir().unwrap();
    let mut s = session(base.path());
    let saved = put(&s, "one\ntwo λ\nthree\n".as_bytes(), Some("text/plain")).unwrap();
    let page = json!({"file_path":saved.token,"offset":2,"limit":1});
    for _ in 0..2 {
        // A repeat must return the text again, not the unchanged-file notice.
        let text = read(&s, &page).unwrap().unwrap();
        let text = text.as_str().unwrap();
        assert!(text.contains("     2→two λ") && text.contains("next offset: 3"));
        assert!(!text.contains("one") && !text.contains("three"));
    }
    let relative = saved
        .path
        .strip_prefix(base.path())
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let edit = json!({"file_path":relative,"old_string":"one","new_string":"changed"});
    let root = s.root.clone();
    assert!(s
        .files
        .run(&root, "Edit", &edit)
        .unwrap_err()
        .contains("Read the existing file"));
    assert_eq!(fs::read(&saved.path).unwrap(), "one\ntwo λ\nthree\n".as_bytes());

    let picture = put(&s, PNG, Some("image/png")).unwrap();
    let blocks = view(&s, &picture).unwrap();
    assert_eq!(blocks[0]["source"]["media_type"], "image/png");
    assert_eq!(blocks[0]["source"]["data"], "iVBORw0KGgoA/w==");
    let lie = put(&s, b"not a picture", Some("image/png")).unwrap();
    assert!(view(&s, &lie).is_err());
}

#[test]
fn changed_renamed_and_copied_entries_are_refused() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let a = put(&s, b"alpha", Some("text/plain")).unwrap();
    let b = put(&s, b"bravo", Some("text/plain")).unwrap();
    let receipt = |saved: &SavedResource| saved.path.with_extension("receipt");

    fs::write(&a.path, b"ALPHA").unwrap();
    assert!(view(&s, &a).is_err());
    fs::write(&a.path, b"alpha").unwrap();
    assert!(view(&s, &a).is_ok());

    // A complete valid pair moved onto another identifier.
    let original = fs::read(receipt(&b)).unwrap();
    fs::copy(&a.path, &b.path).unwrap();
    fs::copy(receipt(&a), receipt(&b)).unwrap();
    assert!(view(&s, &b).is_err());
    fs::write(&b.path, b"bravo").unwrap();
    fs::write(receipt(&b), &original).unwrap();
    assert!(view(&s, &b).is_ok());

    let mut damaged = original;
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(receipt(&b), damaged).unwrap();
    assert!(view(&s, &b).is_err());

    fs::rename(&a.path, a.path.with_extension("md")).unwrap();
    assert!(view(&s, &a).is_err());
}

#[test]
fn only_the_original_session_reads_and_only_by_canonical_token() {
    let base = tempfile::tempdir().unwrap();
    let path = base.path().join(format!("{}.jsonl", Uuid::new_v4()));
    let start = |resume| {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        Session::open(base.path(), &path, resume, provider, Arc::default()).unwrap()
    };
    let owner = start(false);
    let saved = put(&owner, b"private", Some("text/plain")).unwrap();
    let other = session(base.path());
    assert!(view(&other, &saved).is_err());
    // Copying the whole entry into the other session's directory must not transfer access.
    let theirs = put(&other, b"own", None).unwrap();
    let dir = theirs.path.parent().unwrap();
    for file in [saved.path.clone(), saved.path.with_extension("receipt")] {
        fs::copy(&file, dir.join(file.file_name().unwrap())).unwrap();
    }
    assert!(view(&other, &saved).is_err());

    // A fixed identifier with letters: any alias that got through would find a real, valid entry.
    let id = "abcdef01-2345-4678-9abc-def012345678";
    let folder = folder(&owner, false).unwrap();
    let fixed = Uuid::parse_str(id).unwrap();
    let live = AtomicBool::new(false);
    publish(&folder, owner.history.id, fixed, &text_binding(), &b"fixed"[..], &live).unwrap();
    let page = |id: &str| read(&owner, &json!({"file_path":format!("mcp-result:{id}")})).unwrap();
    assert!(page(id).is_ok());
    for bad in [
        "ABCDEF01-2345-4678-9ABC-DEF012345678",
        "abcdef01234546789abcdef012345678",
        "{abcdef01-2345-4678-9abc-def012345678}",
        "urn:uuid:abcdef01-2345-4678-9abc-def012345678",
        "abcdef01-2345-4678-9abc-def012345678.txt",
        "abcdef01-2345-4678-9abc-def012345678#byte=",
        "abcdef01-2345-4678-9abc-def012345678#byte=+1",
        "abcdef01-2345-4678-9abc-def012345678#byte=01",
        "abcdef01-2345-4678-9abc-def012345678#byte=6",
        "./abcdef01-2345-4678-9abc-def012345678",
        "",
    ] {
        assert!(page(bad).is_err(), "{bad}");
    }
    for ordinary in [
        json!({"file_path":"notes.txt"}),
        json!({"file_path":saved.path}),
        json!({}),
        json!(null),
    ] {
        assert!(read(&owner, &ordinary).is_none());
    }
    drop(folder);
    drop(owner);
    let mut resumed = start(true);
    assert!(view(&resumed, &saved).unwrap().as_str().unwrap().contains("private"));
    for (rule, denied) in [
        ("ReadMcpResourceTool", true),
        ("mcp__docs", true),
        ("mcp__docs__ReadMcpResourceTool", true),
        ("mcp__other", false),
        ("mcp__docs__write", false),
    ] {
        resumed.policy = Policy::parse(&json!({"permissions":{"deny":[rule]}})).unwrap();
        assert_eq!(view(&resumed, &saved).is_err(), denied, "{rule}");
    }
}

#[test]
fn redirected_storage_is_neither_written_nor_read() {
    let base = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let results = base.path().join("tool-results");
    junction(&results, outside.path());
    assert!(put(&s, b"x", None).is_err());
    assert!(names(outside.path()).is_empty());
    fs::remove_dir(&results).unwrap();

    let saved = put(&s, b"kept", Some("text/plain")).unwrap();
    let dir = saved.path.parent().unwrap();
    let moved = outside.path().join("moved");
    fs::create_dir(&moved).unwrap();
    for name in names(dir) {
        fs::copy(dir.join(&name), moved.join(&name)).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
    junction(dir, &moved);
    assert!(view(&s, &saved).is_err());
    let before = names(&moved);
    assert!(put(&s, b"x", None).is_err());
    assert_eq!(names(&moved), before);
    fs::remove_dir(dir).unwrap();
}

#[test]
fn redirected_session_directory_is_refused() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("data");
    fs::create_dir(&data).unwrap();
    let link = base.path().join("link");
    junction(&link, &data);
    let mut s = session(&link);
    assert!(put(&s, b"x", None).is_err());
    assert!(!data.join("tool-results").exists());
    // The same valid entry is readable directly, not through the redirected parent.
    let through = s.transcript.clone();
    s.transcript = data.join(through.file_name().unwrap());
    let saved = put(&s, b"kept", Some("text/plain")).unwrap();
    assert!(view(&s, &saved).is_ok());
    s.transcript = through;
    assert!(view(&s, &saved).is_err());
    drop(s);
    fs::remove_dir(&link).unwrap();
}

#[test]
fn failed_publication_keeps_foreign_files_and_removes_its_own() {
    let base = tempfile::tempdir().unwrap();
    let leaf = Folder::open(base.path(), &["results"], true).unwrap();
    let (session, id, live) = (Uuid::new_v4(), Uuid::new_v4(), AtomicBool::new(false));
    for ext in ["txt", "receipt", "pending"] {
        let taken = leaf.path.join(format!("{id}.{ext}"));
        fs::write(&taken, b"foreign").unwrap();
        assert!(publish(&leaf, session, id, &text_binding(), &b"mine"[..], &live).is_err());
        assert_eq!(names(&leaf.path), [format!("{id}.{ext}")]);
        assert_eq!(fs::read(&taken).unwrap(), b"foreign");
        fs::remove_file(&taken).unwrap();
    }
}

#[test]
fn storage_cannot_be_swapped_during_publication() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("root");
    fs::create_dir(&root).unwrap();
    let leaf = Folder::open(&root, &["results"], true).unwrap();
    let away = base.path().join("away");
    assert!(fs::rename(&leaf.path, &away).is_err());
    assert!(fs::remove_dir(&leaf.path).is_err());
    assert!(fs::rename(&root, &away).is_err());
    let file = leaf.path.join("part.bin");
    let part = Part::create(&file).unwrap();
    assert!(fs::rename(&file, &away).is_err());
    assert!(fs::remove_file(&file).is_err());
    drop(part);
    assert!(names(&leaf.path).is_empty());
    let path = leaf.path.clone();
    drop(leaf);
    fs::rename(path, away).unwrap();
}

#[test]
fn large_and_numerous_results_keep_every_byte() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let mut pdf = b"%PDF-1.7\n".to_vec();
    pdf.extend((0..300 * 1024u32).map(|i| ((i * 31) >> 3) as u8));
    let saved = save_stream(
        &s,
        Feed(Cursor::new(pdf.clone()), || Ok(0)),
        Some("application/pdf"),
        "docs",
    )
    .unwrap();
    assert_eq!(saved.bytes, pdf.len() as u64);
    assert_eq!(fs::read(&saved.path).unwrap(), pdf);
    let id = saved.token.strip_prefix(PREFIX).unwrap();
    assert_eq!(verified(&s, id).unwrap().scan.size, saved.bytes);

    let mut png = PNG.to_vec();
    png.resize(MAX_IMAGE as usize + 1, 0);
    let picture = put(&s, &png, Some("image/png")).unwrap();
    let shown = view(&s, &picture).unwrap();
    assert!(shown.as_str().unwrap().contains(picture.path.to_str().unwrap()));

    let dir = saved.path.parent().unwrap();
    for i in 0..2050 {
        fs::write(dir.join(format!("{i}.bin")), b"").unwrap();
    }
    for i in 0..33 {
        let part = format!("part {i}");
        let saved = put(&s, part.as_bytes(), Some("text/plain")).unwrap();
        assert!(view(&s, &saved).unwrap().as_str().unwrap().contains(&part));
    }
}

#[test]
fn failed_or_cancelled_streams_leave_nothing() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let kept = put(&s, b"kept", Some("text/plain")).unwrap();
    let dir = kept.path.parent().unwrap();
    let before = names(dir);
    let data = || Cursor::new(vec![b'x'; 200 * 1024]);
    let broken = Feed(data(), || Err(io::Error::other("disconnected")));
    assert!(save_stream(&s, broken, None, "docs").is_err());
    assert_eq!(names(dir), before);
    // Cancelled after the last byte arrived, before the result is committed.
    let cancelled = Feed(data(), || {
        s.cancel.store(true, Ordering::Release);
        Ok(0)
    });
    assert_eq!(save_stream(&s, cancelled, None, "docs").unwrap_err(), "Cancelled");
    assert_eq!(names(dir), before);
    assert_eq!(view(&s, &kept).unwrap_err(), "Cancelled");
    // Verification passes a held file through the same loop: it stops after the chunk that was under way.
    let large = dir.join("large");
    fs::write(&large, vec![b'x'; 200 * 1024]).unwrap();
    let (stop, mut seen) = (AtomicBool::new(false), 0);
    let stopped = pump(&mut held::content(&large).unwrap(), &stop, |chunk| {
        seen += chunk.len();
        stop.store(true, Ordering::Release);
        Ok(())
    });
    assert_eq!(stopped.err().as_deref(), Some("Cancelled"));
    assert!(seen < 200 * 1024);
    fs::remove_file(&large).unwrap();
    s.cancel.store(false, Ordering::Release);
    assert!(save_text_stream(&s, &b"\xff"[..], READ, &["docs"]).is_err());
    assert_eq!(names(dir), before);
    assert!(view(&s, &kept).is_ok());
}

#[test]
fn recovery_removes_only_proven_leftovers() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    assert_eq!(recover(&s), Ok(0));
    let kept = put(&s, b"kept", Some("text/plain")).unwrap();
    let dir = kept.path.parent().unwrap();
    let leave = |owner: Uuid, named: Uuid, sealed: Uuid| {
        fs::write(dir.join(format!("{named}.bin")), b"part").unwrap();
        fs::write(dir.join(format!("{named}.receipt")), b"").unwrap();
        let mark = seal(marker(owner, sealed, "bin")).unwrap();
        fs::write(dir.join(format!("{named}.pending")), mark).unwrap();
    };
    // Markers of another session, for another identifier, and unreadable ones prove nothing.
    leave(Uuid::new_v4(), Uuid::from_u128(1), Uuid::from_u128(1));
    leave(s.history.id, Uuid::from_u128(2), Uuid::from_u128(3));
    fs::write(dir.join(format!("{}.pending", Uuid::from_u128(4))), b"").unwrap();
    fs::write(dir.join(Uuid::from_u128(5).to_string()), b"language server result").unwrap();
    let before = names(dir);
    let id = Uuid::new_v4();
    leave(s.history.id, id, id);
    assert_eq!(recover(&s), Ok(1));
    assert_eq!(names(dir), before);

    // A crash just before the commit leaves a valid pair beside its marker. It is refused, then removed.
    let whole = put(&s, b"whole", None).unwrap();
    let id = canonical(whole.token.strip_prefix(PREFIX).unwrap()).unwrap();
    assert!(view(&s, &whole).is_ok());
    let mark = entry_path(dir, id, "pending");
    for state in [seal(marker(s.history.id, id, "bin")).unwrap(), Vec::new()] {
        fs::write(&mark, state).unwrap();
        assert!(view(&s, &whole).is_err());
    }
    fs::write(&mark, seal(marker(s.history.id, id, "bin")).unwrap()).unwrap();
    assert_eq!(recover(&s), Ok(1));
    assert_eq!(names(dir), before);

    // A save that is still running keeps its files.
    let running = Feed(Cursor::new(b"running".to_vec()), || {
        assert_eq!(recover(&s), Ok(0));
        Ok(0)
    });
    let saved = save_stream(&s, running, Some("text/plain"), "docs").unwrap();
    assert!(view(&s, &saved).is_ok() && view(&s, &kept).is_ok());
}

#[test]
fn long_output_continues_by_exact_bytes_to_the_tail() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    // One line, with characters of one to four bytes that cross every kind of page and chunk border.
    let line = format!("{}TAIL", "aλ€😀".repeat(12_000));
    let escaped = format!("{}\r\nTAIL", "\"\\\u{1}λ".repeat(14_000));
    for text in [line, escaped, "one\r\ntwo\n".into(), String::new()] {
        let source = Feed(Cursor::new(text.clone().into_bytes()), || Ok(0));
        let saved = save_text_stream(&s, source, READ, &["docs"]).unwrap();
        assert_eq!(saved.bytes, text.len() as u64);
        assert!(pages(&s, &saved) == text);
        // The plain token starts with the same exact page, also for short text with CRLF lines.
        let first = view(&s, &saved).unwrap();
        let (status, exact) = first.as_str().unwrap().split_once('\n').unwrap();
        assert!(text.starts_with(exact));
        assert_eq!(status.contains(BYTE), exact.len() < text.len());
    }
    let lines = save_text_stream(&s, &b"one\r\ntwo\r\n"[..], READ, &["docs"]).unwrap();
    let ranged = read(&s, &json!({"file_path":lines.token,"offset":2,"limit":1}));
    assert!(ranged.unwrap().unwrap().as_str().unwrap().contains("     2→two"));
    let saved = put(&s, "λx".as_bytes(), Some("text/plain")).unwrap();
    let at = |suffix: &str, limit: Value| {
        read(
            &s,
            &json!({"file_path":format!("{}{suffix}", saved.token),"limit":limit}),
        )
        .unwrap()
    };
    assert!(at("#byte=2", Value::Null).unwrap().as_str().unwrap().ends_with("]\nx"));
    assert!(at("#byte=1", Value::Null).is_err());
    assert!(at("#byte=2", json!(1)).is_err());
    let binary = put(&s, b"\xff\xfe", None).unwrap();
    assert!(read(&s, &json!({"file_path":format!("{}#byte=0", binary.token)}))
        .unwrap()
        .is_err());
}

#[test]
fn output_is_closed_by_a_denial_of_any_contributor_or_its_tool() {
    let base = tempfile::tempdir().unwrap();
    let mut s = session(base.path());
    let list = save_text_stream(&s, &b"rows"[..], "ListMcpResourcesTool", &["docs", "wiki"]).unwrap();
    let tool = save_text_stream(&s, &b"reply"[..], "mcp__docs__find", &["docs"]).unwrap();
    let blob = save_embedded_stream(&s, &b"blob"[..], Some("text/plain"), "docs", "mcp__docs__find").unwrap();
    let direct = put(&s, b"direct", Some("text/plain")).unwrap();
    for (rule, list_denied, tool_denied) in [
        ("mcp__wiki", true, false),
        ("mcp__docs", true, true),
        ("ListMcpResourcesTool", true, false),
        ("mcp__wiki__ListMcpResourcesTool", true, false),
        ("mcp__docs__find", false, true),
        ("ReadMcpResourceTool", false, false),
        ("mcp__other", false, false),
    ] {
        s.policy = Policy::parse(&json!({"permissions":{"deny":[rule]}})).unwrap();
        assert_eq!(view(&s, &list).is_err(), list_denied, "{rule}");
        assert_eq!(view(&s, &tool).is_err(), tool_denied, "{rule}");
        assert_eq!(view(&s, &blob).is_err(), tool_denied, "{rule}");
        let direct_denied = matches!(rule, "mcp__docs" | "ReadMcpResourceTool");
        assert_eq!(view(&s, &direct).is_err(), direct_denied, "{rule}");
    }
    for tool in [READ, "mcp__wiki__find", "find"] {
        assert!(
            save_embedded_stream(&s, &b"x"[..], None, "docs", tool).is_err(),
            "{tool}"
        );
    }
    let none: [&str; 0] = [];
    for (helper, servers) in [
        (READ, &none[..]),
        ("ListMcpResourceTemplatesTool", &["docs"][..]),
        ("mcp__docs__find", &["docs", "wiki"][..]),
        ("mcp__docs__find", &["wiki"][..]),
        ("Bash", &["docs"][..]),
        ("mcp__docs__find\nx", &["docs"][..]),
    ] {
        assert!(save_text_stream(&s, &b"x"[..], helper, servers).is_err(), "{helper}");
    }
}
