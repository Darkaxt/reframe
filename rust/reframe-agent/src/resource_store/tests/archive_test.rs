//! docs/agent-resources.md R7/R15, first proof: real MCP replies are saved, archived and restored by the WPF app's
//! own code in other processes, then read by a reopened session. Expected bytes come from the fixture's formula,
//! never from a saved file. CI runs this after building Reframe.Shell.Core.
use super::*;
use crate::process::{frame::json::Watch, resources::ResourceContentBody, Extensions};
use std::collections::BTreeMap;

/// `Get-Blob` in tests/transport.ps1.
fn blob(size: usize, seed: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 7 + (i >> 8) + seed) & 255) as u8).collect()
}

/// Every part of all three replies, in order.
fn originals() -> Vec<Vec<u8>> {
    let mut all = vec![blob(256 * 1024, 0)];
    all.extend((0..33).map(|n| blob(5000, n)));
    let mut text = vec![b'x'; 12 << 20];
    text.extend(b"end");
    all.push(text);
    all
}

fn save_replies(s: &Session) -> Vec<SavedResource> {
    let script = include_str!("../../../tests/transport.ps1");
    let config = json!({ "mcpServers": { "docs": {
        "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", script]
    } } });
    let mut server = Extensions::open(&s.root, &config, &s.cancel).unwrap();
    let watch = Watch {
        cancel: &s.cancel,
        until: None,
    };
    let mut saved = Vec::new();
    for uri in ["x:pdf", "x:parts", "x:text"] {
        let reply = server
            .read_resource("docs", uri, &["docs".to_owned()], &s.cancel)
            .unwrap();
        for part in reply.contents.iter(watch) {
            let part = part.unwrap();
            let mime = part.mime_type.as_ref().map(|mime| mime.within(256).unwrap());
            let mime = mime.as_deref();
            saved.push(
                match &part.body {
                    ResourceContentBody::Text(text) => save_stream(s, text.reader(), Some("text/plain"), "docs"),
                    ResourceContentBody::Blob(blob) => save_stream(s, blob.reader(), mime, "docs"),
                }
                .unwrap(),
            );
        }
    }
    saved
}

fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    names(dir)
        .into_iter()
        .map(|name| {
            let bytes = fs::read(dir.join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

/// Runs one step of the app's archive code in its own process. Returns what it printed, or its error.
fn attempt(step: &str, base: &Path, conversation: Uuid, sha256: &str) -> Result<String, String> {
    let core = std::env::var_os("REFRAME_CORE_DLL").expect("REFRAME_CORE_DLL: the built Reframe.Shell.Core.dll");
    let tool = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-resource-archive.ps1");
    let mut pwsh = Command::new("pwsh");
    pwsh.args(["-NoProfile", "-NonInteractive", "-File"]).arg(tool);
    pwsh.args(["-Step", step, "-Conversation", &conversation.to_string()]);
    pwsh.arg("-Core").arg(core).arg("-Base").arg(base);
    pwsh.env("NO_COLOR", "1");
    if !sha256.is_empty() {
        pwsh.args(["-Sha256", sha256]);
    }
    let done = pwsh.output().unwrap();
    if !done.status.success() {
        return Err(format!("{step}: {}", String::from_utf8_lossy(&done.stderr)));
    }
    Ok(String::from_utf8(done.stdout).unwrap().trim().to_owned())
}

fn app(step: &str, base: &Path, conversation: Uuid, sha256: &str) -> String {
    attempt(step, base, conversation, sha256).unwrap()
}

#[test]
#[ignore = "needs the built Reframe.Shell.Core.dll in REFRAME_CORE_DLL"]
fn mcp_replies_survive_archive_removal_and_restore() {
    let base = tempfile::tempdir().unwrap();
    let work = base.path().join("work");
    let sessions = base.path().join("profile").join("agent-sessions");
    fs::create_dir(&work).unwrap();
    fs::create_dir_all(&sessions).unwrap();
    let id = Uuid::new_v4();
    let transcript = sessions.join(format!("{id}.jsonl"));
    let open = |resume| {
        let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
        Session::open(&work, &transcript, resume, provider, Arc::default()).unwrap()
    };

    let mut s = open(false);
    let provider = s.provider.name.clone();
    let message = json!({"role":"user","content":"read the synthetic resources"});
    s.history.append(&provider, message, "").unwrap();
    let saved = save_replies(&s);
    // The app cannot archive a conversation that is open.
    drop(s);

    let originals = originals();
    assert_eq!(saved.len(), originals.len());
    let results = sessions.join("tool-results").join(id.to_string());
    let (history, files) = (fs::read(&transcript).unwrap(), contents(&results));
    // Each part has its content and its receipt, and no unfinished save is left.
    assert_eq!(files.len(), 2 * saved.len());

    // A pair that is not this conversation's, or content replaced before it was confirmed, stops the retirement.
    let refused = |name: &str| {
        let before = contents(&results);
        let error = attempt("Retire", base.path(), id, "").unwrap_err();
        // PowerShell may wrap its message anywhere, with a bar before each line.
        let text: String = error.split(|c: char| c.is_whitespace() || c == '|').collect();
        assert!(text.contains(name), "{error}");
        assert!(contents(&results) == before);
        assert!(fs::read(&transcript).unwrap() == history);
        assert!(!base.path().join("archives").exists());
    };
    let foreign = put(&session(&sessions), b"foreign", Some("text/plain")).unwrap().path;
    let copies = [foreign.clone(), foreign.with_extension("receipt")].map(|file| {
        let copy = results.join(file.file_name().unwrap());
        fs::copy(&file, &copy).unwrap();
        copy
    });
    refused(foreign.file_stem().unwrap().to_str().unwrap());
    for copy in copies {
        fs::remove_file(copy).unwrap();
    }
    let replaced = &saved[1].path;
    let original = fs::read(replaced).unwrap();
    fs::write(replaced, vec![0; original.len()]).unwrap();
    refused(replaced.file_stem().unwrap().to_str().unwrap());
    fs::write(replaced, original).unwrap();

    let sha256 = app("Retire", base.path(), id, "");
    assert_eq!(sha256.len(), 64, "{sha256}");
    assert!(!transcript.exists());
    for part in &saved {
        assert!(!part.path.exists() && !part.path.with_extension("receipt").exists());
    }
    assert!(!results.exists() || names(&results).is_empty());

    app("Restore", base.path(), id, &sha256);
    assert!(fs::read(&transcript).unwrap() == history);
    assert!(contents(&results) == files);

    let s = open(true);
    assert_eq!(s.history.id, id);
    for (n, (part, original)) in saved.iter().zip(&originals).enumerate() {
        assert_eq!(part.path.parent(), Some(results.as_path()));
        // The check every Read makes first: receipt, session, size and digest. The file stays held meanwhile.
        let held = verified(&s, part.token.strip_prefix(PREFIX).unwrap()).unwrap();
        assert_eq!(held.path, part.path);
        assert!(fs::read(&held.path).unwrap() == *original, "part {n}");
    }
    // Displaying the PDF needs the packaged preview worker, so Read is called for the other two kinds.
    assert_eq!(saved[0].path.extension().unwrap(), "pdf");
    let last_blob = view(&s, &saved[33]).unwrap();
    assert!(last_blob.as_str().unwrap().contains("5000 bytes"));
    let tail = format!("{}{BYTE}{}", saved[34].token, 12 << 20);
    let tail = read(&s, &json!({"file_path":tail})).unwrap().unwrap();
    assert!(tail.as_str().unwrap().ends_with("]\nend"));
}
