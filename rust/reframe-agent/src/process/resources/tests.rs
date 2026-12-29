use super::super::frame::SpoolWriter;
use super::*;
use std::io::Write;
use std::path::Path;

fn server(mode: &str, signal: Option<&Path>) -> Value {
    let script = include_str!("../../../tests/resources.ps1");
    let signal = signal.map_or(String::new(), |path| {
        format!("$env:MCP_FIXTURE_SIGNAL = '{}'; ", path.display())
    });
    let command = format!("$env:MCP_RESOURCE_FIXTURE_MODE = '{mode}'; {signal}{script}");
    json!({ "command": "pwsh", "args": ["-NoProfile", "-NonInteractive", "-Command", command] })
}

fn open(servers: Value) -> (tempfile::TempDir, Extensions) {
    let root = tempfile::tempdir().unwrap();
    let config = json!({ "mcpServers": servers });
    let ext = Extensions::open(root.path(), &config, &AtomicBool::new(false)).unwrap();
    (root, ext)
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Every row as saved, parsed again.
fn rows(list: &ListResourcesOutput) -> Vec<Value> {
    let mut text = String::new();
    list.resources.json().read_to_string(&mut text).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// A value as it comes out of a message.
fn item(json: &str) -> Json {
    let mut spool = SpoolWriter::new();
    write!(spool, "{{\"item\":{json}}}").unwrap();
    let [item] = Json::document(&spool.finish().unwrap(), ["item"], watch()).unwrap();
    item.unwrap()
}

fn watch() -> Watch<'static> {
    static LIVE: AtomicBool = AtomicBool::new(false);
    Watch {
        cancel: &LIVE,
        until: None,
    }
}

fn saved(row: &ResourceRow) -> String {
    let mut out = Vec::new();
    row.write_json(&mut out, watch()).unwrap();
    String::from_utf8(out).unwrap()
}

/// Parts with their text, or their bytes in hexadecimal.
fn parts(read: &ReadResourceOutput) -> Vec<(ResourceContent, String)> {
    let body = |part: &ResourceContent| match &part.body {
        ResourceContentBody::Text(text) => text.within(1 << 20).unwrap(),
        ResourceContentBody::Blob(blob) => {
            let mut bytes = Vec::new();
            blob.reader().read_to_end(&mut bytes).unwrap();
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        }
    };
    let parts = read.contents.iter(watch()).map(|part| part.unwrap());
    parts
        .map(|part| (body(&part), part))
        .map(|(body, part)| (part, body))
        .collect()
}

fn failed(err: ResourceError) -> ServerFailureKind {
    match err {
        ResourceError::ServerFailed(failure) => failure.kind,
        other => panic!("expected a server failure, got {other:?}"),
    }
}

#[test]
fn resource_only_server_paginates_and_cannot_spoof_its_identity() {
    let (_root, mut ext) = open(json!({ "fixture": server("", None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["fixture"]));
    assert_eq!(ext.schemas().len(), 3);
    let list = ext.list_resources(None, &all, &cancel).unwrap();
    assert!(list.failures.is_empty());
    let rows = rows(&list);
    let rows: Vec<_> = rows
        .iter()
        .map(|r| (r["server"].as_str().unwrap(), r["uri"].as_str().unwrap()))
        .collect();
    assert_eq!(rows, [("fixture", "fixture:one"), ("fixture", "fixture:two")]);
    let templates = ext.list_resource_templates(Some("fixture"), &all, &cancel).unwrap();
    assert_eq!(templates.templates[0].uri_template, "fixture:{id}");
    let data = ext.read_resource("fixture", "fixture:two", &all, &cancel).unwrap();
    assert_eq!(parts(&data)[0].1, "MAGNOLIA-59");
}

#[test]
fn ordinary_metadata_survives_without_unknown_or_spoofed_fields() {
    let (_root, mut ext) = open(json!({ "fixture": server("metadata", None) }));
    let list = ext
        .list_resources(None, &names(&["fixture"]), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(
        rows(&list)[0],
        json!({
            "server": "fixture", "name": "full", "uri": "fixture:full", "title": "Title", "size": 42,
            "annotations": { "audience": ["user"], "priority": 0.5, "lastModified": "2026-01-01T00:00:00Z" },
            "icons": [{ "src": "fixture:icon", "sizes": ["48x48"] }],
            "_meta": { "note": "kept" }
        })
    );
}

#[test]
fn metadata_with_a_wrong_type_or_null_is_refused() {
    let row = |key: &str, value: Value| {
        let mut row = json!({ "uri": "x:1", "name": "n" });
        row[key] = value;
        ResourceRow::parse("s", &item(&row.to_string()), watch())
    };
    for (key, value) in [
        ("name", Value::Null),
        ("title", Value::Null),
        ("size", json!("42")),
        ("_meta", json!([])),
        ("icons", json!([{ "src": 1 }])),
        ("annotations", json!({ "priority": 2 })),
        ("annotations", json!({ "audience": ["system"] })),
        ("annotations", json!({ "lastModified": "2026-02-30T00:00:00Z" })),
        ("annotations", json!({ "lastModified": "yesterday" })),
    ] {
        assert!(row(key, value.clone()).is_err(), "{key}: {value}");
    }
    for time in ["2026-01-01T10:20Z", "2026-01-01T10:20:30.123+02:00"] {
        assert!(row("annotations", json!({ "lastModified": time })).is_ok(), "{time}");
    }
}

#[test]
fn empty_opaque_cursor_and_empty_intermediate_page_succeed() {
    let (_root, mut ext) = open(json!({ "fixture": server("empty-cursor", None) }));
    let list = ext
        .list_resources(Some("fixture"), &names(&["fixture"]), &AtomicBool::new(false))
        .unwrap();
    let uris: Vec<_> = rows(&list).into_iter().map(|r| r["uri"].clone()).collect();
    assert_eq!(uris, ["fixture:first", "fixture:last"]);
}

#[test]
fn malformed_and_repeated_cursors_fail_atomically() {
    let (_root, mut ext) = open(json!({
        "bad": server("malformed-cursor", None),
        "loop": server("repeated-cursor", None),
        "good": server("", None)
    }));
    let list = ext
        .list_resources(None, &names(&["bad", "good", "loop"]), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(list.resources.len(), 2);
    assert!(rows(&list).iter().all(|r| r["server"] == "good"));
    let failures: Vec<_> = list
        .failures
        .iter()
        .map(|f| (f.server.as_str(), f.kind.clone()))
        .collect();
    assert_eq!(
        failures,
        [
            ("bad", ServerFailureKind::Protocol),
            ("loop", ServerFailureKind::Protocol)
        ]
    );
}

#[test]
fn legacy_first_page_method_not_found_is_empty_but_late_and_malformed_fail() {
    let (_root, mut ext) = open(json!({
        "legacy": server("legacy-templates", None),
        "late": server("late-method-not-found", None),
        "malformed": server("malformed-legacy-error", None)
    }));
    let (cancel, all) = (AtomicBool::new(false), names(&["late", "legacy", "malformed"]));
    let legacy = ext.list_resource_templates(Some("legacy"), &all, &cancel).unwrap();
    assert!(legacy.templates.is_empty() && legacy.failures.is_empty());
    let late = ext.list_resource_templates(Some("late"), &all, &cancel).unwrap_err();
    assert_eq!(failed(late), ServerFailureKind::JsonRpc(-32601));
    let malformed = ext
        .list_resource_templates(Some("malformed"), &all, &cancel)
        .unwrap_err();
    assert_eq!(failed(malformed), ServerFailureKind::Protocol);
}

/// OpenClaude 2fb88b8 resourceTemplates.test.ts:135-146. The fixture counts its requests in the row name.
#[test]
fn failed_server_is_retried_alone_from_page_one_on_the_same_connection() {
    let (_root, mut ext) = open(json!({
        "broken": server("broken-once", None),
        "good": server("counted", None)
    }));
    let (cancel, all) = (AtomicBool::new(false), names(&["broken", "good"]));
    let rows = |output: &ListTemplatesOutput| -> Vec<(String, String)> {
        output
            .templates
            .iter()
            .map(|t| (t.server.clone(), t.name.clone()))
            .collect()
    };
    let first = ext.list_resource_templates(None, &all, &cancel).unwrap();
    assert_eq!(rows(&first), [("good".into(), "request-1".into())]);
    assert_eq!(first.failures.len(), 1);
    assert_eq!(first.failures[0].server, "broken");
    assert_eq!(first.failures[0].kind, ServerFailureKind::JsonRpc(-32601));
    let retry = ext.list_resource_templates(Some("broken"), &all, &cancel).unwrap();
    assert_eq!(rows(&retry), [("broken".into(), "request-3".into())]);
    let good = ext.list_resource_templates(Some("good"), &all, &cancel).unwrap();
    assert_eq!(rows(&good), [("good".into(), "request-2".into())]);
}

/// The first server answers only after the second one was asked, so a serial traversal fails.
#[test]
fn servers_are_asked_concurrently_and_merged_in_name_order() {
    let dir = tempfile::tempdir().unwrap();
    let signal = dir.path().join("asked");
    let (_root, mut ext) = open(json!({
        "alpha": server("wait-for-signal", Some(&signal)),
        "beta": server("signal", Some(&signal))
    }));
    let list = ext
        .list_resource_templates(None, &names(&["beta", "alpha"]), &AtomicBool::new(false))
        .unwrap();
    assert!(list.failures.is_empty(), "{:?}", list.failures);
    let servers: Vec<_> = list.templates.iter().map(|t| t.server.as_str()).collect();
    assert_eq!(servers, ["alpha", "beta"]);
}

#[test]
fn stalled_and_dead_servers_are_disposed_without_losing_the_healthy_one() {
    let (_root, mut ext) = open(json!({
        "alpha": server("stall", None),
        "beta": server("dies", None),
        "gamma": server("counted", None)
    }));
    let (cancel, all) = (AtomicBool::new(false), names(&["alpha", "beta", "gamma"]));
    let spec = ListSpec {
        timeout: Duration::from_secs(5),
        ..TEMPLATE_LIST
    };
    let list = ext.templates_with(&spec, None, &all, &cancel).unwrap();
    assert_eq!(list.templates.len(), 1);
    assert_eq!(list.templates[0].server, "gamma");
    let kinds: Vec<_> = list.failures.iter().map(|f| f.kind.clone()).collect();
    assert_eq!(kinds, [ServerFailureKind::Timeout, ServerFailureKind::Disconnected]);
    let live: Vec<_> = ext.servers.iter().map(Option::is_some).collect();
    assert_eq!(live, [false, false, true]);
    // The next list still names the missing coverage, and does not relaunch anything.
    let again = ext.list_resource_templates(None, &all, &cancel).unwrap();
    assert_eq!(again.templates[0].name, "request-2");
    assert!(again.failures.iter().all(|f| f.kind == ServerFailureKind::Disconnected));
    assert_eq!(again.failures.len(), 2);
}

#[test]
fn cancellation_settles_all_servers_and_keeps_idle_connections() {
    let dir = tempfile::tempdir().unwrap();
    let signal = dir.path().join("asked");
    let (_root, mut ext) = open(json!({
        "alpha": server("stall", Some(&signal)),
        "beta": server("counted", None)
    }));
    let (cancel, all) = (AtomicBool::new(false), names(&["alpha", "beta"]));
    let started = Instant::now();
    let result = thread::scope(|scope| {
        scope.spawn(|| {
            while !signal.exists() && started.elapsed() < Duration::from_secs(20) {
                thread::sleep(Duration::from_millis(10));
            }
            // Lets the healthy server finish, so its connection is idle when the cancellation arrives.
            thread::sleep(Duration::from_secs(2));
            cancel.store(true, Ordering::Relaxed);
        });
        ext.list_resource_templates(None, &all, &cancel)
    });
    assert_eq!(result.unwrap_err(), ResourceError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(40));
    assert!(ext.servers[0].is_none());
    cancel.store(false, Ordering::Relaxed);
    let beta = ext.list_resource_templates(Some("beta"), &all, &cancel).unwrap();
    assert_eq!(beta.templates[0].name, "request-2");
}

#[test]
fn denied_servers_are_neither_asked_nor_named() {
    let (_root, mut ext) = open(json!({
        "alpha": server("dies", None),
        "beta": server("counted", None)
    }));
    let (cancel, scope) = (AtomicBool::new(false), names(&["beta"]));
    let list = ext.list_resource_templates(None, &scope, &cancel).unwrap();
    assert_eq!(list.templates.len(), 1);
    assert!(list.failures.is_empty());
    assert!(ext.servers[0].is_some());
    let denied = |server: &str| ResourceError::UnknownServer {
        server: server.into(),
        available: names(&["beta"]),
    };
    // A denied name and a missing one give the same answer.
    for name in ["alpha", "missing"] {
        assert_eq!(
            ext.list_resources(Some(name), &scope, &cancel).unwrap_err(),
            denied(name)
        );
        assert_eq!(
            ext.list_resource_templates(Some(name), &scope, &cancel).unwrap_err(),
            denied(name)
        );
        assert_eq!(
            ext.read_resource(name, "x:1", &scope, &cancel).unwrap_err(),
            denied(name)
        );
    }
    assert!(ext
        .list_resource_templates(None, &[], &cancel)
        .unwrap()
        .templates
        .is_empty());
    let refusal = ext.check_resource_target("alpha", &scope).unwrap_err();
    assert_eq!(refusal, denied("alpha").message());
}

#[test]
fn empty_server_means_all_for_resources_but_an_unknown_name_for_templates() {
    let (_root, mut ext) = open(json!({ "fixture": server("", None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["fixture"]));
    assert_eq!(ext.list_resources(Some(""), &all, &cancel).unwrap().resources.len(), 2);
    assert_eq!(
        ext.list_resource_templates(None, &all, &cancel)
            .unwrap()
            .templates
            .len(),
        1
    );
    assert_eq!(
        ext.list_resource_templates(Some(""), &all, &cancel).unwrap_err(),
        ResourceError::UnknownServer {
            server: String::new(),
            available: all
        }
    );
}

#[test]
fn ordinary_results_above_100k_units_reach_the_caller_complete() {
    let (_root, mut ext) = open(json!({ "fixture": server("large-list", None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["fixture"]));
    let list = ext.list_resources(None, &all, &cancel).unwrap();
    let rows = rows(&list);
    let tails: Vec<_> = rows
        .iter()
        .map(|r| r["description"].as_str().unwrap())
        .map(|text| (text.len(), &text[60_000..]))
        .collect();
    assert_eq!(tails, [(60_004, "end1"), (60_004, "end2")]);
    let read = ext.read_resource("fixture", "fixture:long", &all, &cancel).unwrap();
    let text = &parts(&read)[0].1;
    assert_eq!((text.len(), &text[120_000..]), (120_003, "end"));
}

#[test]
fn template_limits_accept_the_exact_size_and_refuse_one_more() {
    let mut bytes = TemplateBytes(2);
    assert!(bytes.add(&"x".repeat(TEMPLATE_SERVER_BYTE_LIMIT - 5)).is_ok());
    assert!(bytes.add("xx").is_ok()); // comma and two bytes
    assert_eq!(bytes.0, TEMPLATE_SERVER_BYTE_LIMIT);
    assert!(TemplateBytes(2)
        .add(&"x".repeat(TEMPLATE_SERVER_BYTE_LIMIT - 1))
        .is_err());

    let entry = |server: &str, padding: usize| ResourceTemplateEntry {
        server: server.into(),
        uri_template: "界".repeat(padding),
        name: "n".into(),
        title: None,
        description: None,
        mime_type: None,
        annotations: None,
    };
    let units = |rows: &[ResourceTemplateEntry]| {
        let rows: Vec<Value> = rows.iter().map(template_to_json).collect();
        Value::Array(rows).to_string().encode_utf16().count()
    };
    let empty = units(&[entry("a", 0), entry("b", 0)]);
    let padding = TEMPLATE_COMBINED_UTF16_LIMIT - empty - 50_000;
    let mut rows = [entry("a", 50_000), entry("b", padding)];
    assert_eq!(units(&rows), 100_000);
    assert!(check_template_total(&rows).is_ok());
    rows[1].uri_template.push('x');
    assert!(matches!(
        check_template_total(&rows),
        Err(ResourceError::LimitExceeded(_))
    ));
}

#[test]
fn read_handles_mixed_text_blob_empty_and_bad_base64() {
    let (_root, mut ext) = open(json!({ "fixture": server("mixed-read", None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["fixture"]));
    let mixed = ext.read_resource("fixture", "fixture:mixed", &all, &cancel).unwrap();
    assert_eq!(mixed.contents.len(), 2);
    let mixed = parts(&mixed);
    assert_eq!((mixed[0].1.as_str(), mixed[1].1.as_str()), ("hello", "010203"));
    assert!(matches!(mixed[1].0.body, ResourceContentBody::Blob(_)));
    assert_eq!(
        mixed[1].0.mime_type.as_ref().unwrap().within(64).unwrap(),
        "application/octet-stream"
    );
    let bad = ext
        .read_resource("fixture", "fixture:bad-blob", &all, &cancel)
        .unwrap_err();
    assert_eq!(failed(bad), ServerFailureKind::Protocol);
    // Neither a bad item nor an unsendable URI costs the live connection.
    let long = "x".repeat(super::super::INPUT);
    assert!(matches!(
        ext.read_resource("fixture", &long, &all, &cancel),
        Err(ResourceError::InvalidInput(_))
    ));
    let empty = ext.read_resource("fixture", "fixture:empty", &all, &cancel).unwrap();
    assert_eq!(empty.contents.len(), 0);
}

/// Lists `exact` and `over` together, and expects only the complete rows of `exact` and a live connection to both.
fn assert_limit(exact: &str, over: &str, rows: usize, message: &str) {
    let (_root, mut ext) = open(json!({ "exact": server(exact, None), "over": server(over, None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["exact", "over"]));
    let list = ext.list_resources(None, &all, &cancel).unwrap();
    assert_eq!(list.resources.len(), rows);
    assert!(self::rows(&list).iter().all(|r| r["server"] == "exact"));
    assert_eq!(list.failures.len(), 1);
    assert_eq!(list.failures[0].server, "over");
    assert_eq!(list.failures[0].kind, ServerFailureKind::LimitExceeded);
    assert!(
        list.failures[0].message.contains(message),
        "{}",
        list.failures[0].message
    );
    for name in ["exact", "over"] {
        let read = ext.read_resource(name, "fixture:two", &all, &cancel).unwrap();
        assert_eq!(parts(&read)[0].1, "MAGNOLIA-59");
    }
}

/// The fixture exits on request 101, so the limit must apply before another page is requested.
#[test]
fn one_hundred_pages_are_complete_but_a_cursor_on_the_last_one_fails() {
    assert_limit("pages-exact", "pages-over", MCP_LIST_PAGE_LIMIT, "page limit (100)");
}

#[test]
fn ten_thousand_rows_are_complete_but_one_more_fails() {
    assert_limit("rows-exact", "rows-over", MCP_LIST_ITEM_LIMIT, "item limit (10000)");
}

#[test]
fn cursor_too_long_to_send_back_fails_without_partial_rows() {
    assert_limit("", "long-cursor", 2, "cursor does not fit");
}

#[test]
fn list_changed_during_traversal_aborts_server_atomically() {
    let (_root, mut ext) = open(json!({ "fixture": server("list-changed", None) }));
    let err = ext
        .list_resources(Some("fixture"), &names(&["fixture"]), &AtomicBool::new(false))
        .unwrap_err();
    assert_eq!(failed(err), ServerFailureKind::ListChanged);
}

#[test]
fn distinguishes_unknown_and_unsupported_servers() {
    let (_root, mut ext) = open(json!({ "tools_only": server("no-resources", None) }));
    let (cancel, all) = (AtomicBool::new(false), names(&["tools_only"]));
    assert_eq!(
        ext.read_resource("tools_only", "x:1", &all, &cancel).unwrap_err(),
        ResourceError::UnsupportedServer {
            server: "tools_only".into()
        }
    );
    assert_eq!(
        ext.read_resource("missing", "x:1", &all, &cancel).unwrap_err(),
        ResourceError::UnknownServer {
            server: "missing".into(),
            available: all
        }
    );
}

#[test]
fn rejects_unsafe_template_identifier_and_nfkc_sanitizes_fullwidth_text() {
    let (_root, mut ext) = open(json!({
        "unsafe": server("unsafe-template", None),
        "fullwidth": server("fullwidth-template", None)
    }));
    let (cancel, all) = (AtomicBool::new(false), names(&["fullwidth", "unsafe"]));
    let err = ext.list_resource_templates(Some("unsafe"), &all, &cancel).unwrap_err();
    assert_eq!(failed(err), ServerFailureKind::Protocol);
    let fw = ext.list_resource_templates(Some("fullwidth"), &all, &cancel).unwrap();
    assert_eq!(fw.templates.len(), 1);
    assert_eq!(fw.templates[0].uri_template, "fixture:\u{FF21}{id}");
    assert_eq!(fw.templates[0].name, "ABC 123");
    assert_eq!(sanitize::template_text("").unwrap(), "");
}

const LARGE: usize = 5 << 20;

#[test]
fn rows_above_four_mebibytes_keep_every_standard_field_in_full() {
    let large = "x".repeat(LARGE);
    let row = format!(
        r#"{{ "unknown" : "{large}", "uri":"x:{large}", "name":"n", "icons":[{{"src":"{large}","extra":1}}],
            "_meta": {{ "a b" : [ 1.50 , "\u0041 \/" ] }} }}"#
    );
    let row = ResourceRow::parse("s", &item(&row), watch()).unwrap();
    let expected = format!(
        r#"{{"server":"s","name":"n","uri":"x:{large}","icons":[{{"src":"{large}"}}],"_meta":{{"a b":[1.50,"A /"]}}}}"#
    );
    assert!(saved(&row) == expected);
}

#[test]
fn completion_index_is_small_and_says_what_it_leaves_out() {
    let mut writer = RowWriter::new("s");
    let row = |uri: &str, text: &str| item(&json!({ "uri": uri, "name": "n", "description": text }).to_string());
    writer.push(&row("x:1", "short"), watch()).unwrap();
    writer.push(&row(&"y".repeat(5000), "short"), watch()).unwrap();
    writer.push(&row("x:3", &"界".repeat(400)), watch()).unwrap();
    // Enough rows for more than the limit of the index.
    let filler = row(&"z".repeat(4000), "short");
    for _ in 0..2500 {
        writer.push(&filler, watch()).unwrap();
    }
    let rows = ResourceRows(vec![writer.finish().unwrap()]);
    let index = rows.index(watch()).unwrap();
    let hint = |n: usize| (index.hints[n].uri.as_deref(), index.hints[n].shortened);
    assert_eq!(hint(0), (Some("x:1"), false));
    assert_eq!(hint(1), (None, true));
    assert_eq!(hint(2), (Some("x:3"), true));
    assert_eq!(index.hints[2].description.as_deref(), Some("界".repeat(170).as_str()));
    assert!(index.omitted > 0);
    assert_eq!(index.hints.len() + index.omitted, 2503);
    assert_eq!((rows.len(), rows.iter(watch()).count()), (2503, 2503));
}

#[test]
fn templates_are_limited_by_what_is_kept_of_them() {
    let large = "x".repeat(LARGE);
    let parse = |row: String| sanitize::project_template("s", &item(&row), watch());
    let row = parse(format!(
        r#"{{"icons":[{{"src":"{large}"}}],"_meta":{{"a":"{large}"}},"uriTemplate":"x:{{id}}","name":"{large}"}}"#
    ))
    .unwrap();
    assert_eq!((row.uri_template.as_str(), row.name.len()), ("x:{id}", 2048));
    // The start of the text is removed, so the result is further back than the first read.
    let hidden = "\u{200b}".repeat(30_000) + "seen";
    let row = parse(json!({ "uriTemplate": "x:1", "name": hidden }).to_string()).unwrap();
    assert_eq!(row.name, "seen");
    let over = parse(format!(r#"{{"uriTemplate":"{large}","name":"n"}}"#));
    assert!(matches!(over, Err(RpcError::Oversized(_))));
}

#[test]
fn a_large_uri_or_type_does_not_lose_the_other_parts() {
    let large = "x".repeat(LARGE);
    let reply = item(&format!(
        r#"{{"contents":[{{"uri":"x:{large}","mimeType":"text/plain; p={large}","text":"one"}},{{"uri":"x:2","blob":"AQID"}}]}}"#
    ));
    let contents = ResourceContents::parse(&reply, watch()).unwrap();
    let parts: Vec<_> = contents.iter(watch()).map(|part| part.unwrap()).collect();
    assert_eq!(parts.len(), 2);
    let size = std::io::copy(&mut parts[0].uri.reader(), &mut std::io::sink()).unwrap();
    assert_eq!(size, LARGE as u64 + 2);
    let (mime, complete) = parts[0].mime_type.as_ref().unwrap().prefix(12).unwrap();
    assert_eq!((mime.as_str(), complete), ("text/plain; ", false));
}
