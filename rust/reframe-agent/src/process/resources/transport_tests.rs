//! Large replies of a real child process, through the same requests as small ones.
use super::*;
use crate::process::CallError;
use std::path::Path;

fn open(signal: &Path) -> (tempfile::TempDir, Extensions) {
    let script = include_str!("../../../tests/transport.ps1");
    let command = format!("$env:MCP_FIXTURE_SIGNAL = '{}'; {script}", signal.display());
    let config = json!({ "mcpServers": { "big": {
        "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", command]
    } } });
    let root = tempfile::tempdir().unwrap();
    let ext = Extensions::open(root.path(), &config, &AtomicBool::new(false)).unwrap();
    (root, ext)
}

fn blob(size: usize, seed: usize) -> Vec<u8> {
    (0..size).map(|i| ((i * 7 + (i >> 8) + seed) & 255) as u8).collect()
}

fn bytes(content: &ResourceContent) -> Vec<u8> {
    let mut out = Vec::new();
    match &content.body {
        ResourceContentBody::Text(text) => text.reader().read_to_end(&mut out),
        ResourceContentBody::Blob(blob) => blob.reader().read_to_end(&mut out),
    }
    .unwrap();
    out
}

#[test]
fn large_and_many_parts_arrive_byte_for_byte_on_one_connection() {
    let (_root, mut ext) = open(Path::new("unused"));
    let (cancel, all) = (AtomicBool::new(false), ["big".to_owned()]);
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    let pdf = ext.read_resource("big", "x:pdf", &all, &cancel).unwrap();
    let parts = ext.read_resource("big", "x:parts", &all, &cancel).unwrap();
    let text = ext.read_resource("big", "x:text", &all, &cancel).unwrap();
    // Read after later replies arrived: a result does not depend on the connection.
    let pdf: Vec<_> = pdf.contents.iter(watch).map(|part| part.unwrap()).collect();
    assert_eq!(
        pdf[0].mime_type.as_ref().unwrap().within(64).unwrap(),
        "application/pdf"
    );
    assert!(bytes(&pdf[0]) == blob(256 * 1024, 0));
    assert_eq!(parts.contents.len(), 33);
    for (n, part) in parts.contents.iter(watch).enumerate() {
        let part = part.unwrap();
        assert_eq!(part.uri.within(64).unwrap(), format!("x:{n}"));
        assert!(bytes(&part) == blob(5000, n), "part {n}");
    }
    let text = bytes(&text.contents.iter(watch).next().unwrap().unwrap());
    assert_eq!((text.len(), &text[12 << 20..]), ((12 << 20) + 3, &b"end"[..]));
}

#[test]
fn list_above_the_memory_limit_is_iterated_and_saved_complete() {
    let (_root, mut ext) = open(Path::new("unused"));
    let (cancel, all) = (AtomicBool::new(false), ["big".to_owned()]);
    let list = ext.list_resources(None, &all, &cancel).unwrap();
    assert!(list.failures.is_empty(), "{:?}", list.failures);
    let watch = Watch {
        cancel: &cancel,
        until: None,
    };
    let rows = list.resources.iter(watch).map(|row| row.unwrap());
    let uris: Vec<_> = rows.map(|row| row.uri.within(64).unwrap()).collect();
    assert_eq!(
        (uris.len(), uris[0].as_str(), uris[59].as_str()),
        (60, "x:1-1", "x:3-20")
    );
    let mut saved = String::new();
    list.resources.json().read_to_string(&mut saved).unwrap();
    assert_eq!(saved.encode_utf16().count() as u64, list.resources.utf16_units());
    let rows: Vec<Value> = serde_json::from_str(&saved).unwrap();
    assert_eq!((rows.len(), &rows[59]["server"]), (60, &json!("big")));
    assert_eq!(rows[59]["_meta"]["large"].as_str().unwrap().len(), 5 << 20);
    assert!(rows[59].get("unknown").is_none());
    assert_eq!(Value::Array(rows).to_string(), saved);
}

#[test]
fn cancelling_a_half_received_reply_drops_it_with_its_connection() {
    let dir = tempfile::tempdir().unwrap();
    let signal = dir.path().join("half");
    let (_root, mut ext) = open(&signal);
    let (cancel, all) = (AtomicBool::new(false), ["big".to_owned()]);
    let started = Instant::now();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            while !signal.exists() && started.elapsed() < Duration::from_secs(20) {
                thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        ext.read_resource("big", "x:stall", &all, &cancel)
    });
    assert_eq!(result.unwrap_err(), ResourceError::Cancelled);
    assert!(signal.exists() && ext.servers[0].is_none());
}

#[test]
fn an_empty_list_is_still_a_json_array() {
    let rows = ResourceRows(vec![RowWriter::new("a").finish().unwrap()]);
    let (mut json, mut byte) = (Vec::new(), [0]);
    let mut reader = rows.json();
    while reader.read(&mut byte).unwrap() == 1 {
        json.push(byte[0]);
    }
    assert_eq!((json.as_slice(), rows.utf16_units()), (&b"[]"[..], 2));
}

/// Before, one large icon that is not even kept lost the whole list or stopped the server.
#[test]
fn large_ignored_fields_lose_neither_templates_nor_tools() {
    let (_root, mut ext) = open(Path::new("unused"));
    let (cancel, all) = (AtomicBool::new(false), ["big".to_owned()]);
    assert_eq!(ext.schemas()[0]["name"], "mcp__big__fail");
    let list = ext.list_resource_templates(None, &all, &cancel).unwrap();
    assert!(list.failures.is_empty(), "{:?}", list.failures);
    let row = template_to_json(&list.templates[0]);
    assert_eq!(row, json!({ "server": "big", "uriTemplate": "x:{id}", "name": "n" }));
}

#[test]
fn error_data_never_reaches_the_caller_and_the_connection_survives() {
    let (_root, mut ext) = open(Path::new("unused"));
    let cancel = AtomicBool::new(false);
    for (code, auth, text) in [
        (-32602, false, "MCP error -32602: bad input"),
        (401, true, "MCP server requires authorization (401)"),
    ] {
        let error = ext
            .call_tool("mcp__big__fail", &json!({ "code": code }), &cancel)
            .unwrap_err();
        assert!(!format!("{error:?}").contains("SECRET"));
        assert!(matches!(&error, CallError::Failed(error) if error.needs_auth() == auth));
        assert_eq!(error.into_string(), text);
    }
}
