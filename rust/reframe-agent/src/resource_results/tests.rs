//! Synthetic replies, parsed by the real transport types. Results are read back through the real session Read.
use super::*;
use crate::{
    permissions::Policy,
    process::{
        resources::{ResourceTemplateEntry, ServerFailureKind},
        Extensions,
    },
    resource_store, Provider,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

const TOOL: &str = "mcp__docs__fetch";
const GIF: &str = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
const GIF_B: &str = "R0lGODlhAQABAIAAAP8AAP8A/yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
static LIVE: AtomicBool = AtomicBool::new(false);

fn live() -> Watch<'static> {
    Watch {
        cancel: &LIVE,
        until: None,
    }
}

fn session(base: &Path) -> Session {
    let path = base.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    Session::open(base, &path, false, provider, Arc::default()).unwrap()
}

fn budget() -> ImageBudget {
    ImageBudget {
        bytes: 2 << 20,
        images: 20,
    }
}

fn value(json: &str) -> Json {
    let mut spool = SpoolWriter::new();
    write!(spool, "{{\"v\":{json}}}").unwrap();
    let [value] = Json::document(&spool.finish().unwrap(), ["v"], live()).unwrap();
    value.unwrap()
}

fn reply(json: &str) -> ToolReply {
    ToolReply::parse("docs", value(json), live()).unwrap()
}

fn run(s: &Session, json: &str) -> Converted {
    tool(s, TOOL, &reply(json), &mut budget()).ok().unwrap()
}

fn texts(blocks: &[Value]) -> Vec<&str> {
    blocks.iter().map(|b| b["text"].as_str().unwrap()).collect()
}

fn token(text: &str) -> &str {
    let start = text.find("mcp-result:").unwrap();
    let text = &text[start..];
    let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || "-:".contains(c)));
    &text[..end.unwrap_or(text.len())]
}

fn open(s: &Session, token: &str) -> Result<Value, String> {
    resource_store::read(s, &json!({"file_path":token})).unwrap()
}

/// Follows the continuation offsets, as the model would.
fn pages(s: &Session, token: &str) -> String {
    let (mut next, mut all) = (token.to_owned(), String::new());
    loop {
        let page = open(s, &next).unwrap();
        let (status, text) = page.as_str().unwrap().split_once('\n').unwrap();
        all.push_str(text);
        match status.split_once("file_path=") {
            Some((_, rest)) => next = rest.split_once(". ").unwrap().0.to_owned(),
            None => return all,
        }
    }
}

fn mixed() -> String {
    format!(
        r#"[{{"type":"text","text":"\uff21\u200bB"}},
        {{"type":"resource_link","name":"guide\n\u202ex","uri":"x:\u200ba","description":"why"}},
        {{"type":"image","mimeType":"image/gif","data":"{GIF}"}},
        {{"type":"resource","resource":{{"uri":"x:note","text":"last \ufeffwords"}}}},
        {{"type":"audio","mimeType":"audio/wav","data":"AQID"}},
        {{"type":"resource","resource":{{"uri":"x:pic","mimeType":"IMAGE/GIF; a=b","blob":"{GIF}"}}}},
        {{"type":"resource","resource":{{"uri":"x:raw","mimeType":"application/x-odd","blob":"AAEC/w=="}}}}]"#
    )
}

fn check_mixed(s: &Session, texts: &[&str], result: &Converted) {
    assert_eq!(texts.len(), 7);
    assert_eq!(texts[0], "AB");
    assert_eq!(texts[1], "[Resource link from docs: guide x] x:\\u{200b}a (why)");
    assert!(texts[2].starts_with("[Image from docs] Image 1 of this result"));
    assert_eq!(texts[3], "[Resource from docs at x:note] last words");
    assert!(texts[4].starts_with("[Audio from docs] Binary content (audio/wav, 3 bytes) saved to "));
    assert!(texts[5].starts_with("[Resource from docs at x:pic] Image 2 of this result"));
    assert!(texts[6].starts_with("[Resource from docs at x:raw] Binary content (application/x-odd, 4 bytes)"));
    assert_eq!(result.images.len(), 2);
    assert!(result.images.iter().all(|b| b["source"]["data"] == GIF));
    assert_eq!(open(s, token(texts[5])).unwrap()[0]["source"]["data"], GIF);
    let path = texts[6].split_once("saved to ").unwrap().1;
    let path = PathBuf::from(path.split_once(". To view").unwrap().0);
    assert_eq!(fs::read(path).unwrap(), [0, 1, 2, 255]);
    let content = json!(result.content).to_string();
    for shown in [&content, &result.hook.to_string(), &result.display] {
        assert!(!shown.contains(GIF) && !shown.contains("AAEC"));
        assert!(shown.contains("last words"));
    }
    assert_eq!(result.hook["images"], json!(["image/gif", "image/gif"]));
}

#[test]
fn mixed_tool_blocks_stay_in_order_and_every_original_is_retrievable() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let mut left = budget();
    let reply = reply(&format!(r#"{{"content":{},"isError":true}}"#, mixed()));
    let result = tool(&s, TOOL, &reply, &mut left).ok().unwrap();
    assert!(result.is_error && result.hook["isError"] == true);
    check_mixed(&s, &texts(&result.content), &result);
    assert_eq!((left.images, left.bytes), (18, (2 << 20) - 2 * 42));
}

#[test]
fn prompt_messages_use_the_same_blocks_and_keep_their_roles() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let blocks: Vec<Value> = serde_json::from_str(&mixed()).unwrap();
    let roles = ["user", "assistant", "user", "assistant", "user", "user", "assistant"];
    let messages: Vec<_> = roles
        .iter()
        .zip(blocks)
        .map(|(role, content)| json!({"role":role,"content":content}))
        .collect();
    let raw = value(&json!({"messages":messages}).to_string());
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    let kept: Vec<_> = result.content.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(kept, roles);
    let texts: Vec<_> = result
        .content
        .iter()
        .map(|m| m["content"][0]["text"].as_str().unwrap())
        .collect();
    check_mixed(&s, &texts, &result);
    assert_eq!(
        result.image_placements,
        [
            ImagePlacement {
                index: 2,
                role: Some("user")
            },
            ImagePlacement {
                index: 5,
                role: Some("user")
            },
        ]
    );
}

#[test]
fn a_large_prompt_becomes_one_user_message_with_every_role_in_the_saved_file() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let long = "p".repeat(30_000);
    let message = |role: &str| json!({"role":role,"content":{"type":"text","text":long}});
    let raw = value(&json!({"messages":[message("user"), message("assistant")]}).to_string());
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    assert_eq!((result.content.len(), &result.content[0]["role"]), (1, &json!("user")));
    let saved = pages(&s, token(result.content[0]["content"][0]["text"].as_str().unwrap()));
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved[1]["role"], "assistant");
    assert_eq!(saved[1]["content"][0]["text"], long);
}

#[test]
fn legacy_result_wins_and_follows_javascript_string_without_leaking_objects() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    for (legacy, expected) in [
        (r#""a\u200bb""#, "ab"),
        ("null", "null"),
        ("false", "false"),
        ("1.50", "1.5"),
        (r#"{"secret":"LEAK"}"#, "[object Object]"),
        (
            r#"[1,null,["x",[null,true]],{"secret":["LEAK"]},null]"#,
            "1,,x,,true,[object Object],",
        ),
        ("[]", "(mcp__docs__fetch completed with no output)"),
    ] {
        let result = run(
            &s,
            &format!(r#"{{"content":[{{"type":"text","text":"no"}}],"structuredContent":{{}},"toolResult":{legacy}}}"#),
        );
        assert_eq!(texts(&result.content), [expected], "{legacy}");
        assert!(!result.hook.to_string().contains("LEAK") && !result.display.contains("LEAK"));
    }
    let result = run(&s, r#"{"content":[], "structuredContent": {"b": 1, "a": [ "x y" ]}}"#);
    assert_eq!(texts(&result.content), [r#"{"b":1,"a":["x y"]}"#]);
    let blank = run(&s, r#"{"content":[{"type":"text","text":""}]}"#);
    assert_eq!(texts(&blank.content), ["(mcp__docs__fetch completed with no output)"]);
    assert!(tool(&s, TOOL, &reply("{}"), &mut budget()).is_err());
}

#[test]
fn numbers_print_as_in_javascript() {
    for (number, text) in [
        (-0.0, "0"),
        (100.0, "100"),
        (-12.25, "-12.25"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (0.000001, "0.000001"),
        (0.00000125, "0.00000125"),
        (1.5e-7, "1.5e-7"),
        (f64::INFINITY, "Infinity"),
    ] {
        assert_eq!(legacy::number(number), text);
    }
}

#[test]
fn only_text_above_the_threshold_is_saved_and_its_tail_can_be_read() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let convert = |text: &str| run(&s, &json!({"content":[{"type":"text","text":text}]}).to_string());
    // An astral character counts as two units, as in JavaScript.
    let exact = "\u{1f600}".repeat(25_000);
    let result = convert(&exact);
    assert_eq!(texts(&result.content), [exact.as_str()]);
    assert!(result.hook.get("saved").is_none());
    let escaped = "\"\\\u{1}".repeat(24_000) + "end";
    for text in [exact + "x", escaped, "x".repeat(120_000) + "end"] {
        let result = convert(&text);
        let shown = texts(&result.content);
        assert!(shown.len() == 1 && shown[0].len() < 4_000);
        assert_eq!(pages(&s, token(shown[0])), text);
        // The whole hook payload may have 64 KiB.
        assert!(result.hook.to_string().len() < 40_000);
        assert_eq!(result.hook["shortened"], true);
        let path = result.hook["saved"]["path"].as_str().unwrap();
        let read_token = result.hook["saved"]["readFilePath"].as_str().unwrap();
        assert!(result.display.contains(path) && result.display.contains("Display shortened"));
        assert!(result.display.contains(&format!("Read file_path={read_token}")));
        assert!(result.display.find(read_token).unwrap() < 4_096);
        assert!(!result.display.contains('\u{1}'));
    }
}

#[test]
fn a_failed_save_never_becomes_a_clipped_success() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    // The store refuses a tool of another server, which stands for any storage failure.
    let convert = |content: Value| {
        let reply = reply(&json!({"content":content}).to_string());
        tool(&s, "mcp__other__fetch", &reply, &mut budget()).ok().unwrap()
    };
    let result = convert(json!([
        {"type":"audio","mimeType":"audio/wav","data":"AQID"},
        {"type":"image","mimeType":"image/gif","data":GIF},
        {"type":"text","text":"after"}
    ]));
    let shown = texts(&result.content);
    assert!(shown[0].contains("(audio/wav, 3 bytes) could not be saved to disk"));
    assert!(shown[1].contains("Image 1 of this result") && shown[1].contains("could not be saved"));
    assert_eq!((shown[2], result.images.len(), result.is_error), ("after", 1, false));
    let text = "y".repeat(100_000);
    let result = convert(json!([{"type":"text","text":text}]));
    assert_eq!(texts(&result.content), [text.as_str()]);
    let result = convert(json!([{"type":"text","text":text + "y"}]));
    assert!(result.is_error && result.hook["isError"] == true && result.hook.get("saved").is_none());
    assert!(texts(&result.content)[0].contains("could not be saved"));
    assert!(result.display.contains("could not be saved"));
    assert!(result.hook["error"].as_str().unwrap().contains("could not be saved"));
    assert!(result.hook.to_string().len() <= 40_000);
}

#[test]
fn an_image_without_budget_or_with_a_false_label_keeps_its_saved_original() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let content = format!(
        r#"{{"content":[{{"type":"image","mimeType":"image/gif","data":"{GIF}"}},
        {{"type":"image","mimeType":"image/png","data":"AQID"}},{{"type":"image","mimeType":"image/gif","data":"{GIF}"}}]}}"#
    );
    let mut one = ImageBudget {
        bytes: 1 << 20,
        images: 1,
    };
    let result = tool(&s, TOOL, &reply(&content), &mut one).ok().unwrap();
    assert_eq!((result.images.len(), one.images), (1, 0));
    let shown = texts(&result.content);
    assert!(shown[1].contains("Image not attached") && shown[1].contains("saved to"));
    assert!(shown[2].contains("No image budget remains"));
    assert_eq!(open(&s, token(shown[2])).unwrap()[0]["source"]["data"], GIF);
}

#[test]
fn cancellation_is_not_an_item_error() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let reply = reply(&format!(r#"{{"content":{}}}"#, mixed()));
    s.cancel.store(true, Ordering::Release);
    assert!(tool(&s, TOOL, &reply, &mut budget()).is_err());
    assert!(!base.path().join("tool-results").exists());
}

#[test]
fn text_is_sanitized_alike_however_it_is_split() {
    struct Bytes<'a>(&'a [u8], usize);
    impl Read for Bytes<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let size = out.len().min(self.1);
            self.0.read(&mut out[..size])
        }
    }
    let part = "e\u{301} \u{ff21}\u{200b}か\u{3099}\u{202e}\u{e000}界\u{1f600}\r\n";
    let text = part.repeat(2_000);
    // Fullwidth A, composed letters, and no invisible, direction or private characters.
    let expected = "\u{e9} Aが界\u{1f600}\r\n".repeat(2_000);
    for size in [1, 7, 4096] {
        let mut clean = String::new();
        text::sanitize(Bytes(text.as_bytes(), size), &LIVE, |part| {
            clean.push_str(part);
            Ok(())
        })
        .unwrap();
        assert!(clean == expected, "{size}");
    }
}

fn servers(modes: &[(&str, &str)]) -> (tempfile::TempDir, Extensions) {
    let script = include_str!("../../tests/resources.ps1");
    let mut config = json!({"mcpServers":{}});
    for (name, mode) in modes {
        let command = format!("$env:MCP_RESOURCE_FIXTURE_MODE = '{mode}'; {script}");
        config["mcpServers"][*name] =
            json!({"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",command]});
    }
    let root = tempfile::tempdir().unwrap();
    let ext = Extensions::open(root.path(), &config, &LIVE).unwrap();
    (root, ext)
}

#[test]
fn direct_read_names_saved_blobs_in_place_and_shows_no_contents_as_empty() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let (_root, mut ext) = servers(&[("docs", "mixed-read")]);
    let mut get = |uri: &str| {
        let output = ext.read_resource("docs", uri, &["docs".into()], &LIVE).unwrap();
        read(&s, uri, &output).ok().unwrap()
    };
    let empty_read = get("fixture:empty");
    assert_eq!(texts(&empty_read.content), [r#"{"contents":[]}"#]);
    assert!(empty_read
        .display
        .starts_with("ReadMcpResourceTool docs fixture:empty\n"));
    assert!(empty_read.display.contains("[No content returned]"));
    assert_eq!(empty_read.meta["empty"], true);
    let result = get("fixture:mixed");
    assert!(result.display.starts_with("ReadMcpResourceTool docs fixture:mixed\n"));
    let shown: Value = serde_json::from_str(texts(&result.content)[0]).unwrap();
    assert_eq!(shown["contents"][0], json!({"uri":"fixture:mixed","text":"hello"}));
    let blob = &shown["contents"][1];
    assert_eq!(blob["uri"], "fixture:mixed");
    assert_eq!(blob["mimeType"], "application/octet-stream");
    assert_eq!(blob["size"], 3);
    assert_eq!(fs::read(blob["blobSavedTo"].as_str().unwrap()).unwrap(), [1, 2, 3]);
    let note = blob["text"].as_str().unwrap();
    let start = "[Resource from docs at fixture:mixed] Binary content (application/octet-stream, 3 bytes)";
    assert!(note.starts_with(start));
    assert_eq!(token(note), blob["readFilePath"]);
    assert!(open(&s, token(note)).is_ok());
    assert!(!result.hook.to_string().contains("AQID"));
}

#[test]
fn a_saved_incomplete_list_names_failed_servers_everywhere_and_obeys_a_later_denial() {
    let base = tempfile::tempdir().unwrap();
    let mut s = session(base.path());
    let (_root, mut ext) = servers(&[("bad", "malformed-cursor"), ("good", "large-list")]);
    let both = ["bad".to_owned(), "good".to_owned()];
    let output = ext.list_resources(None, &both, &LIVE).unwrap();
    let result = list(&s, None, &output).ok().unwrap();
    let shown = texts(&result.content);
    let coverage: Value = serde_json::from_str(shown[0]).unwrap();
    assert!(coverage["incomplete"] == true && !result.is_error);
    assert_eq!(coverage["failedServers"][0]["server"], "bad");
    assert_eq!(output.answered, [count("good", 2)]);
    assert_eq!(coverage["answeredServers"], json!([{"server":"good","count":2}]));
    assert_eq!(result.hook["failedServers"], coverage["failedServers"]);
    assert!(result.display.contains("Incomplete, failed servers: bad (protocol)"));
    let saved: Value = serde_json::from_str(&pages(&s, token(shown[1]))).unwrap();
    assert_eq!(saved["failedServers"], coverage["failedServers"]);
    let rows = saved["resources"].as_array().unwrap();
    assert!(rows.len() == 2 && rows[1]["description"].as_str().unwrap().ends_with("end2"));
    for server in ["bad", "good"] {
        s.policy = Policy::parse(&json!({"permissions":{"deny":[format!("mcp__{server}")]}})).unwrap();
        assert!(open(&s, token(shown[1])).is_err(), "{server}");
    }
}

fn count(server: &str, count: usize) -> ServerCount {
    let server = server.to_owned();
    ServerCount { server, count }
}

#[test]
fn an_empty_answer_beside_a_failure_is_incomplete_but_no_answer_is_an_error() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let (_root, mut ext) = servers(&[("bad", "dies"), ("empty", "legacy-templates")]);
    let both = ["bad".to_owned(), "empty".to_owned()];
    let some = ext.list_resource_templates(None, &both, &LIVE).unwrap();
    assert_eq!(some.answered, [count("empty", 0)]);
    let result = templates(&s, None, &some).ok().unwrap();
    assert!(!result.is_error && result.hook["incomplete"] == true);
    assert!(result.display.contains("Answered, with number of entries: empty (0)"));

    let (_root, mut ext) = servers(&[("bad", "malformed-cursor")]);
    let mut none = ext.list_resources(None, &both, &LIVE).unwrap();
    assert!(none.answered.is_empty() && none.resources.is_empty());
    let result = list(&s, None, &none).ok().unwrap();
    assert!(result.is_error && result.hook["isError"] == true);
    assert_eq!(result.hook["failedServers"][0]["server"], "bad");
    assert!(texts(&result.content)[0].contains(r#""server":"bad""#));
    none.answered.push(count("empty", 0));
    assert!(!list(&s, None, &none).ok().unwrap().is_error);
    none.failures.clear();
    assert_eq!(texts(&list(&s, None, &none).ok().unwrap().content), [NO_RESOURCES]);
}

#[test]
fn hook_value_stays_bounded_when_every_server_fails_at_length() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let failures = (0..8).map(|n| ServerFailure {
        server: format!("{n}").repeat(64),
        kind: ServerFailureKind::Protocol,
        message: "\u{1}\"".repeat(50_000),
    });
    let output = ListTemplatesOutput {
        templates: Vec::new(),
        answered: Vec::new(),
        failures: failures.collect(),
    };
    let result = templates(&s, None, &output).ok().unwrap();
    assert!(result.is_error && result.hook.to_string().len() <= 40_000);
    assert_eq!(result.hook["failedServers"].as_array().unwrap().len(), 8);
}

#[test]
fn many_short_blocks_stay_inline_in_order_with_their_roles() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let blocks: Vec<_> = (0..1_001)
        .map(|n| json!({"type":"text","text":format!("t{n}")}))
        .collect();
    let expected: Vec<_> = (0..1_001).map(|n| format!("t{n}")).collect();
    // The second tool cannot be saved to, so an unneeded save would show as an error.
    for name in [TOOL, "mcp__other__fetch"] {
        let reply = reply(&json!({"content":blocks}).to_string());
        let result = tool(&s, name, &reply, &mut budget()).ok().unwrap();
        assert!(!result.is_error && result.hook.get("saved").is_none());
        assert_eq!(result.content.len(), 1_000);
        assert_eq!(texts(&result.content).join("\n"), expected.join("\n"));
    }
    let mut messages: Vec<_> = blocks.iter().map(|b| json!({"role":"user","content":b})).collect();
    messages.push(json!({"role":"assistant","content":{"type":"text","text":"reply"}}));
    let raw = value(&json!({"messages":messages}).to_string());
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    assert_eq!(result.content.len(), 1_002);
    assert_eq!(result.content[999]["content"][0]["text"], "t999");
    assert_eq!(result.content[1_000]["content"][0]["text"], "t1000");
    let last = json!({"role":"assistant","content":[{"type":"text","text":"reply"}]});
    assert_eq!(result.content[1_001], last);
}

#[test]
fn templates_are_complete_and_never_saved() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let entry = ResourceTemplateEntry {
        server: "docs".into(),
        uri_template: "x".repeat(90_000),
        name: "n".into(),
        title: None,
        description: None,
        mime_type: None,
        annotations: None,
    };
    let output = ListTemplatesOutput {
        templates: vec![entry],
        answered: vec![count("docs", 1)],
        failures: Vec::new(),
    };
    let result = templates(&s, None, &output).ok().unwrap();
    let rows: Value = serde_json::from_str(texts(&result.content)[0]).unwrap();
    assert_eq!(rows[0]["uriTemplate"].as_str().unwrap().len(), 90_000);
    assert!(result.hook.get("saved").is_none() && !base.path().join("tool-results").exists());
}

#[test]
fn long_first_text_with_later_blob_keeps_both_read_tokens_in_display_prefix() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let long = "a".repeat(70_000);
    let content = json!([
        {"type":"text","text":long},
        {"type":"resource","resource":{"uri":"x:raw","mimeType":"application/octet-stream","blob":"AQID"}}
    ]);
    let result = run(&s, &json!({"content":content}).to_string());
    let saved_token = result.hook["saved"]["readFilePath"].as_str().unwrap();
    let blob_token = result.meta["blobs"][0]["readFilePath"].as_str().unwrap();
    assert!(result.display.find(saved_token).unwrap() < 4_096);
    assert!(result.display.find(blob_token).unwrap() < 4_096);
    assert!(result.display.len() <= 48 * 1024);
    assert!(!result.display.contains("AQID"));
    assert!(open(&s, saved_token).is_ok());
    assert!(open(&s, blob_token).is_ok());
}

#[test]
fn many_saved_blobs_bound_display_and_meta_with_durable_read_access() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let blocks: Vec<_> = (0..40)
        .map(|n| {
            json!({
                "type":"resource",
                "resource":{"uri":format!("x:blob-{n}"),"mimeType":"application/octet-stream","blob":"AQID"}
            })
        })
        .collect();
    let result = run(&s, &json!({"content":blocks}).to_string());
    assert!(result.display.len() <= 48 * 1024);
    assert!(result.event_display().len() <= 8 * 1024 + 32);
    assert!(result.meta["blobs"].as_array().unwrap().len() <= 8);
    assert!(result.meta["blobsOmitted"].as_u64().unwrap() >= 32);
    let overflow_token = result.meta["blobsReadFilePath"].as_str().unwrap();
    assert!(result.display.contains(overflow_token));
    let full_index = pages(&s, overflow_token);
    assert_eq!(full_index.matches("Read file_path=mcp-result:").count(), 40);
}

#[test]
fn prompt_past_max_blocks_keeps_separate_ordered_user_images_and_assistant_inline_and_persisted() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());

    // Inline case (> 1,000 messages, <= 50,000 UTF-16 units).
    let mut inline_messages: Vec<_> = (0..1_000)
        .map(|n| json!({"role":"user","content":{"type":"text","text":format!("u{n}")}}))
        .collect();
    inline_messages.push(json!({"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}}));
    inline_messages.push(json!({"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}}));
    inline_messages.push(json!({"role":"assistant","content":{"type":"image","mimeType":"image/gif","data":GIF}}));
    let raw = value(&json!({"messages":inline_messages}).to_string());
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let mut result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    assert!(result.hook.get("saved").is_none());
    assert_eq!(result.content.len(), 1_003);
    assert_eq!(result.content[999]["content"][0]["text"], "u999");
    assert_eq!(result.content[1_000]["role"], "user");
    assert_eq!(result.content[1_001]["role"], "user");
    assert_eq!(result.content[1_002]["role"], "assistant");
    assert_eq!(
        result.image_placements,
        [
            ImagePlacement {
                index: 1_000,
                role: Some("user")
            },
            ImagePlacement {
                index: 1_001,
                role: Some("user")
            },
            ImagePlacement {
                index: 1_002,
                role: Some("assistant")
            },
        ]
    );
    let messages = result.take_prompt_messages();
    assert_eq!(messages.len(), 1_003);
    assert_eq!(messages[1_000]["content"][1]["source"]["data"], GIF);
    assert_eq!(messages[1_001]["content"][1]["source"]["data"], GIF_B);
    assert_eq!(messages[1_002]["content"][1]["source"]["data"], GIF);

    // Persisted case (> 1,000 messages and > 50,000 UTF-16 units).
    let pad = "p".repeat(54);
    let mut persisted_messages: Vec<_> = (0..1_000)
        .map(|n| json!({"role":"user","content":{"type":"text","text":format!("u{n:04}:{pad}")}}))
        .collect();
    persisted_messages.push(json!({"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}}));
    persisted_messages.push(json!({"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}}));
    persisted_messages.push(json!({"role":"assistant","content":{"type":"image","mimeType":"image/gif","data":GIF}}));
    let raw = value(&json!({"messages":persisted_messages}).to_string());
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let mut result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    assert!(result.hook.get("saved").is_some());
    assert_eq!(result.content.len(), 4);
    assert_eq!(
        result.image_placements,
        [
            ImagePlacement {
                index: 1,
                role: Some("user")
            },
            ImagePlacement {
                index: 2,
                role: Some("user")
            },
            ImagePlacement {
                index: 3,
                role: Some("assistant")
            },
        ]
    );
    let messages = result.take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "user", "user", "assistant"]);
    let head = messages[0]["content"][0]["text"].as_str().unwrap();
    assert!(head.contains("<persisted-output>"));
    assert_eq!(messages[0]["content"].as_array().unwrap().len(), 1);
    assert!(messages[1]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Prompt message 1001 (user) shortened"));
    assert_eq!(messages[1]["content"][1]["source"]["data"], GIF);
    assert!(messages[2]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Prompt message 1002 (user) shortened"));
    assert_eq!(messages[2]["content"][1]["source"]["data"], GIF_B);
    assert!(messages[3]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Prompt message 1003 (assistant) shortened"));
    assert_eq!(messages[3]["content"][1]["source"]["data"], GIF);

    let saved: Value = serde_json::from_str(&pages(&s, token(head))).unwrap();
    let saved = saved.as_array().unwrap();
    assert_eq!(saved.len(), 1_003);
    assert_eq!(saved[1_000]["role"], "user");
    assert_eq!(saved[1_001]["role"], "user");
    assert_eq!(saved[1_002]["role"], "assistant");
}

#[test]
fn persisted_prompt_projection_preserves_intervening_assistant_and_distinct_images() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let long = "a".repeat(60_000) + "tail";
    let raw = value(
        &json!({"messages":[
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}},
            {"role":"assistant","content":{"type":"text","text":long}},
            {"role":"user","content":{"type":"resource","resource":{"uri":"x:img-b","mimeType":"image/gif","blob":GIF_B}}}
        ]})
        .to_string(),
    );
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let mut result = prompt(&s, &reply, &mut budget()).ok().unwrap();
    assert_eq!(
        result.image_placements,
        [
            ImagePlacement {
                index: 0,
                role: Some("user")
            },
            ImagePlacement {
                index: 2,
                role: Some("user")
            },
        ]
    );
    for shown in [
        json!(&result.content).to_string(),
        result.hook.to_string(),
        result.display.clone(),
    ] {
        assert!(!shown.contains(GIF) && !shown.contains(GIF_B));
    }
    let messages = result.take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    let head = messages[0]["content"][0]["text"].as_str().unwrap();
    assert!(head.contains("<persisted-output>"));
    assert_eq!(messages[0]["content"].as_array().unwrap().len(), 2);
    assert_eq!(messages[0]["content"][1]["source"]["data"], GIF);
    let middle = messages[1]["content"][0]["text"].as_str().unwrap();
    assert_eq!(messages[1]["content"].as_array().unwrap().len(), 1);
    assert!(middle.contains("Prompt message 2 (assistant) omitted") && !middle.contains("<persisted-output>"));
    let tail_msg = messages[2]["content"][0]["text"].as_str().unwrap();
    assert_eq!(messages[2]["content"].as_array().unwrap().len(), 2);
    assert!(tail_msg.contains("Prompt message 3 (user) shortened") && !tail_msg.contains("<persisted-output>"));
    assert_eq!(messages[2]["content"][1]["source"]["data"], GIF_B);

    let saved: Value = serde_json::from_str(&pages(&s, token(head))).unwrap();
    assert_eq!(saved.as_array().unwrap().len(), 3);
    assert_eq!(saved[0]["role"], "user");
    assert_eq!(saved[1]["role"], "assistant");
    assert_eq!(saved[1]["content"][0]["text"], long);
    assert_eq!(saved[2]["role"], "user");
    let text_a = saved[0]["content"][0]["text"].as_str().unwrap();
    let text_b = saved[2]["content"][0]["text"].as_str().unwrap();
    assert!(text_b.contains("x:img-b"));
    assert_eq!(open(&s, token(text_a)).unwrap()[0]["source"]["data"], GIF);
    assert_eq!(open(&s, token(text_b)).unwrap()[0]["source"]["data"], GIF_B);
}

#[test]
fn persisted_prompt_projection_keeps_same_role_images_separate_and_preserves_mixed_gaps() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    let raw = value(
        &json!({"messages":[
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}},
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}},
            {"role":"assistant","content":{"type":"text","text":"b".repeat(60_000)}}
        ]})
        .to_string(),
    );
    let reply = PromptReply::parse("docs", &raw, live()).unwrap();
    let messages = prompt(&s, &reply, &mut budget()).ok().unwrap().take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "user", "assistant"]);
    assert_eq!(messages[0]["content"][1]["source"]["data"], GIF);
    assert_eq!(messages[1]["content"][1]["source"]["data"], GIF_B);
    assert_eq!(messages[2]["content"].as_array().unwrap().len(), 1);
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["content"][0]["text"].as_str().unwrap().contains("<persisted-output>"))
            .count(),
        1
    );

    let mixed_gap = value(
        &json!({"messages":[
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}},
            {"role":"user","content":{"type":"text","text":"u".repeat(20_000)}},
            {"role":"assistant","content":{"type":"text","text":"a".repeat(20_000)}},
            {"role":"user","content":{"type":"text","text":"v".repeat(20_000)}},
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}}
        ]})
        .to_string(),
    );
    let reply = PromptReply::parse("docs", &mixed_gap, live()).unwrap();
    let messages = prompt(&s, &reply, &mut budget()).ok().unwrap().take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "user", "assistant", "user", "user"]);
    assert_eq!(messages[0]["content"][1]["source"]["data"], GIF);
    assert_eq!(messages[4]["content"][1]["source"]["data"], GIF_B);
    assert_eq!(
        messages
            .iter()
            .filter(|m| m["content"][0]["text"].as_str().unwrap().contains("<persisted-output>"))
            .count(),
        1
    );
}

#[test]
fn prompt_save_failure_preserves_inline_and_projected_image_boundaries() {
    let base = tempfile::tempdir().unwrap();
    let s = session(base.path());
    // Empty server name fails resource_store binding, exercising both save-failure paths.
    let mid = "x".repeat(60_000);
    let raw_mid = value(
        &json!({"messages":[
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}},
            {"role":"assistant","content":{"type":"text","text":mid}},
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}}
        ]})
        .to_string(),
    );
    let mut inline = prompt(&s, &PromptReply::parse("", &raw_mid, live()).unwrap(), &mut budget())
        .ok()
        .unwrap();
    assert!(!inline.is_error && inline.hook.get("saved").is_none());
    let messages = inline.take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(messages[0]["content"][1]["source"]["data"], GIF);
    assert_eq!(messages[1]["content"][0]["text"], mid);
    assert_eq!(messages[2]["content"][1]["source"]["data"], GIF_B);

    let huge = "x".repeat(110_000);
    let raw_huge = value(
        &json!({"messages":[
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF}},
            {"role":"assistant","content":{"type":"text","text":huge}},
            {"role":"user","content":{"type":"image","mimeType":"image/gif","data":GIF_B}}
        ]})
        .to_string(),
    );
    let mut failed = prompt(&s, &PromptReply::parse("", &raw_huge, live()).unwrap(), &mut budget())
        .ok()
        .unwrap();
    assert!(failed.is_error && failed.hook["isError"] == true && failed.hook.get("saved").is_none());
    let messages = failed.take_prompt_messages();
    let roles: Vec<_> = messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert!(messages[0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("could not be saved"));
    assert_eq!(messages[0]["content"][1]["source"]["data"], GIF);
    assert_eq!(messages[1]["content"].as_array().unwrap().len(), 1);
    assert!(messages[1]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("Prompt message 2 (assistant) omitted"));
    assert_eq!(messages[2]["content"][1]["source"]["data"], GIF_B);
}
