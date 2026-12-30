use super::json::{Json, Watch};
use super::reply::{Block, PromptReply, ToolReply};
use super::*;
use crate::process::resources::ResourceContentBody;
use crate::process::rpc::Envelope;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static LIVE: AtomicBool = AtomicBool::new(false);
fn watch() -> Watch<'static> {
    Watch {
        cancel: &LIVE,
        until: None,
    }
}

/// Delivers at most this many bytes per read, as a pipe may.
struct Pieces<R>(R, usize);
impl<R: Read> Read for Pieces<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let size = buffer.len().min(self.1);
        self.0.read(&mut buffer[..size])
    }
}

fn spool(text: &str) -> Spool {
    let mut writer = SpoolWriter::new();
    writer.write_all(text.as_bytes()).unwrap();
    writer.finish().unwrap()
}

/// The value as a field of a document, because only documents are parsed.
fn value(json: &str) -> Json {
    let [value] = Json::document(&spool(&format!("{{\"v\":{json}}}")), ["v"], watch()).unwrap();
    value.unwrap()
}

fn text(content: &json::JsonText) -> String {
    content.within(1 << 20).unwrap()
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn wait_until_empty(dir: &Path) {
    let started = Instant::now();
    while files(dir) > 0 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "temporary file left behind"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn lines_split_at_any_chunk_border() {
    for size in [1, 2, 7, CHUNK] {
        let stream = Pieces(&b"{\"id\":1}\r\n{\"id\":2}\n\n{\"id\":3}"[..], size);
        let frames = read_frames(stream);
        for id in [1, 2] {
            let [found] = Json::document(&frames.recv().unwrap().unwrap(), ["id"], watch()).unwrap();
            assert_eq!(found.unwrap().value(8).unwrap(), id);
        }
        let blank = frames.recv().unwrap().unwrap();
        assert!(Json::document(&blank, [], watch()).is_err());
        assert!(matches!(frames.recv().unwrap(), Err(RpcError::MalformedFrame(_))));
        assert!(frames.recv().is_err());
    }
}

/// The line end counts. The read that ends the line also brings the next message, which the original would count,
/// depending on how the pipe split the stream.
#[test]
fn exact_wire_limit_passes_and_one_byte_more_fails() {
    assert_eq!(WIRE_LIMIT, 134_217_728);
    let dir = tempfile::tempdir().unwrap();
    for limit in [300_000, WIRE_LIMIT] {
        let line = |size: u64| io::repeat(b'x').take(size - 1).chain(&b"\n{}\n"[..]);
        let frames = frames_within(line(limit), limit, dir.path());
        assert_eq!(frames.recv().unwrap().unwrap().len(), limit);
        assert_eq!(frames.recv().unwrap().unwrap().len(), 3);
        let frames = frames_within(line(limit + 1), limit, dir.path());
        assert!(matches!(frames.recv().unwrap(), Err(RpcError::MalformedFrame(_))));
        assert!(frames.recv().is_err());
    }
    wait_until_empty(dir.path());
}

#[test]
fn large_blob_is_decoded_from_one_private_file_that_goes_with_its_last_reader() {
    let dir = tempfile::tempdir().unwrap();
    let start: &[u8] = br#"{"jsonrpc":"2.0","id":1,"result":{"isError":false,"content":[{"type":"resource","resource":{"uri":"x:1","blob":""#;
    // "\/\u002f//" decodes to the same three bytes as "////".
    let end = b"\\/\\u002f//\"}}]}}\n";
    let stream = start.chain(io::repeat(b'A').take(12 << 20)).chain(&end[..]);
    let frames = frames_within(Pieces(stream, 4093), WIRE_LIMIT, dir.path());
    let frame = frames.recv().unwrap().unwrap();
    assert_eq!(files(dir.path()), 1);
    let [result] = Json::document(&frame, ["result"], watch()).unwrap();
    let reply = ToolReply::parse("trusted", result.unwrap(), watch()).unwrap();
    let Some(Ok(Block::Resource(content))) = reply.blocks(watch()).next() else {
        panic!("expected a resource");
    };
    let ResourceContentBody::Blob(blob) = content.body else {
        panic!("expected a blob");
    };
    // The address is a range of the same file, so it would keep it as well.
    drop((frame, reply, content.uri));
    let (mut size, mut tail, mut buffer) = (0, Vec::new(), vec![0; CHUNK]);
    let mut reader = blob.reader();
    loop {
        let count = reader.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        size += count;
        tail.extend(buffer[..count].iter().filter(|byte| **byte != 0));
    }
    assert_eq!((size, tail), ((9 << 20) + 3, vec![0xff; 3]));
    assert_eq!(files(dir.path()), 1);
    drop((blob, reader));
    assert_eq!(files(dir.path()), 0);
}

/// Cancellation, a timeout and a lost connection all drop the receiver and then end the process behind the pipe.
#[test]
fn abandoned_partial_message_leaves_no_file() {
    struct Pipe(Receiver<Vec<u8>>);
    impl Read for Pipe {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Ok(bytes) = self.0.recv() else {
                return Ok(0);
            };
            buffer[..bytes.len()].copy_from_slice(&bytes);
            Ok(bytes.len())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (tx, rx) = mpsc::sync_channel(0);
    let frames = frames_within(Pipe(rx), WIRE_LIMIT, dir.path());
    for _ in 0..4 {
        tx.send(vec![b'x'; CHUNK]).unwrap();
    }
    // The fourth chunk was taken, so the third one was written, which is above the memory limit.
    assert_eq!(files(dir.path()), 1);
    drop(frames);
    drop(tx);
    wait_until_empty(dir.path());
}

#[test]
fn accepts_exactly_the_documents_serde_accepts() {
    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let deep = [nested(127), nested(128), format!("{{\"a\":{}}}", nested(127))];
    let documents = [
        "{}",
        " {\"a\" : [ 1 , -0.5e+3 , true , false , null ] } \r\n",
        "[]",
        "[1,]",
        "[,1]",
        "{\"a\":1,}",
        "{\"a\"}",
        "{a:1}",
        "{} {}",
        "",
        " ",
        "nul",
        "nulll",
        "01",
        "-",
        "1.",
        ".5",
        "1e",
        "+1",
        "-01",
        "\"\\x\"",
        "\"\\u12g4\"",
        "\"\\ud83d\\ude00\"",
        "\"\\ud83d\"",
        "\"\\ude00\"",
        "\"\\ud83d\\u0041\"",
        "\"\t\"",
        "\"open",
        "[\"a\" \"b\"]",
        "{\"a\":{\"b\":[{}]}}",
        "[1 2]",
        "[}",
    ];
    for document in documents.iter().copied().chain(deep.iter().map(String::as_str)) {
        let ours = Json::document(&spool(document), [], watch());
        let serde = serde_json::from_str::<Value>(document);
        assert_eq!(ours.is_ok(), serde.is_ok(), "{document}");
    }
    let mut writer = SpoolWriter::new();
    writer.write_all(b"[\"\xff\"]").unwrap();
    assert!(Json::document(&writer.finish().unwrap(), [], watch()).is_err());
}

#[test]
fn strings_survive_buffer_borders_and_are_escaped_again() {
    for shift in 0..24 {
        let expected = "a".repeat(CHUNK - 20 + shift) + "é界😀\"\\\n\u{1}\u{7f}end";
        let plain = serde_json::to_string(&expected).unwrap();
        for json in [plain.clone(), plain.replace("é界😀", "\\u00e9\\u754C\\ud83d\\ude00")] {
            let content = value(&json).text().unwrap();
            assert_eq!(text(&content), expected);
            let mut out = Vec::new();
            content.write_json(&mut out, watch()).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), plain);
        }
    }
    let content = value("\"a界\"").text().unwrap();
    assert_eq!(content.within(4).unwrap(), "a界");
    for limit in [1, 2, 3] {
        assert!(matches!(content.within(limit), Err(RpcError::Oversized(_))));
    }
}

#[test]
fn utf16_length_counts_as_javascript_does() {
    let text = "a界😀é".repeat(30_000);
    let spool = spool(&text);
    assert!(spool.len() > MEMORY as u64);
    assert_eq!(spool.utf16_units(), text.encode_utf16().count() as u64);
}

#[test]
fn fields_compare_decoded_keys_and_the_last_one_counts() {
    let object = value(r#"{"a":1,"\u0061":2,"b":{"a":3},"c":null}"#);
    let [a, b, c, d] = object.fields(["a", "b", "c", "d"], watch()).unwrap();
    assert_eq!(a.unwrap().value(8).unwrap(), 2);
    assert_eq!(b.unwrap().value(8).unwrap(), json!({ "a": 3 }));
    assert!(c.unwrap().is_null() && d.is_none());
    assert!(matches!(object.value(8), Err(RpcError::Oversized(_))));
}

#[test]
fn messages_need_version_and_a_usable_id() {
    let parse = |text: &str| Envelope::parse(&spool(text), watch());
    assert!(parse(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_ok());
    for text in [
        "[]".into(),
        r#"{"id":1,"result":{}}"#.into(),
        r#"{"jsonrpc":"1.0","id":1,"result":{}}"#.into(),
        r#"{"jsonrpc":"2.0","id":1,"result":{}"#.into(),
        format!(r#"{{"jsonrpc":"2.0","method":"ping","id":"{}"}}"#, "x".repeat(70_000)),
    ] {
        assert!(matches!(parse(&text), Err(RpcError::MalformedFrame(_))), "{:.60}", text);
    }
}

#[test]
fn cancelled_or_expired_validation_stops() {
    let cancelled = AtomicBool::new(true);
    let frame = spool("{}");
    let parse = |cancel, until| Json::document(&frame, [], Watch { cancel, until }).unwrap_err();
    assert_eq!(parse(&cancelled, None), RpcError::Cancelled);
    assert_eq!(parse(&LIVE, Some(Instant::now())), RpcError::Timeout);
    assert!(!LIVE.load(Ordering::Relaxed));
}

#[test]
fn mixed_tool_blocks_keep_their_order_and_the_trusted_server() {
    let reply = value(
        &json!({ "content": [
            { "type": "text", "text": "one" },
            { "type": "image", "mimeType": "image/png", "data": "AQID" },
            { "type": "resource", "resource": { "uri": "x:1", "text": "two" } },
            { "type": "resource_link", "uri": "x:2", "name": "link", "server": "spoofed" },
            { "type": "audio", "mimeType": "audio/wav", "data": "" }
        ], "isError": true })
        .to_string(),
    );
    let reply = ToolReply::parse("trusted", reply, watch()).unwrap();
    assert!(reply.is_error && reply.legacy.is_none() && reply.structured.is_none());
    let blocks: Vec<_> = reply.blocks(watch()).map(Result::unwrap).collect();
    let [Block::Text(one), Block::Image { mime_type, data }, Block::Resource(two), Block::Link(link), Block::Audio { .. }] =
        &blocks[..]
    else {
        panic!("wrong order: {blocks:?}");
    };
    assert_eq!((text(one), text(mime_type)), ("one".into(), "image/png".into()));
    let mut bytes = Vec::new();
    data.reader().read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [1, 2, 3]);
    assert!(matches!(&two.body, ResourceContentBody::Text(body) if text(body) == "two"));
    assert_eq!((link.server.as_str(), text(&link.uri).as_str()), ("trusted", "x:2"));
}

/// The bad item is the last one, so a check that only covers the first ones would publish a prefix.
#[test]
fn one_bad_block_refuses_the_whole_reply_without_blaming_the_transport() {
    for bad in [
        json!({ "type": "image", "mimeType": "image/png", "data": "A===" }),
        json!({ "type": "image", "data": "AQID" }),
        json!({ "type": "resource", "resource": { "uri": "x:1", "blob": "AQID", "text": "both" } }),
        json!({ "type": "resource", "resource": { "uri": "x:1", "blob": "*" } }),
        json!({ "type": "unknown" }),
        json!("text"),
    ] {
        let good = json!({ "type": "text", "text": "good" });
        let tool = value(&json!({ "content": [good.clone(), bad.clone()] }).to_string());
        let error = ToolReply::parse("s", tool, watch()).unwrap_err();
        assert!(error.keeps_connection(), "{bad}: {error:?}");
        let messages = [good, bad].map(|content| json!({ "role": "user", "content": content }));
        let prompt = value(&json!({ "messages": messages }).to_string());
        assert!(PromptReply::parse("s", &prompt, watch())
            .unwrap_err()
            .keeps_connection());
    }
}

#[test]
fn prompt_messages_share_the_block_reader() {
    let prompt = value(
        &json!({ "messages": [
            { "role": "user", "content": { "type": "text", "text": "ask" } },
            { "role": "assistant", "content": { "type": "resource", "resource": { "uri": "x:1", "blob": "AQID" } } }
        ] })
        .to_string(),
    );
    let reply = PromptReply::parse("s", &prompt, watch()).unwrap();
    let messages: Vec<_> = reply.messages(watch()).map(Result::unwrap).collect();
    assert_eq!((reply.server.as_str(), messages.len()), ("s", 2));
    assert!(messages[0].role == "user" && matches!(messages[0].content, Block::Text(_)));
    assert!(messages[1].role == "assistant" && matches!(messages[1].content, Block::Resource(_)));
}

#[test]
fn large_structured_and_legacy_results_are_streamed_without_a_tree() {
    let mut writer = SpoolWriter::new();
    writer
        .write_all(b"{\"v\":{\"structuredContent\":{ \"rows\" : [")
        .unwrap();
    for n in 0..200_000 {
        write!(writer, "{}{{ \"n\": {n} }}", if n == 0 { "" } else { " , " }).unwrap();
    }
    writer.write_all(b"] },\"toolResult\":\"old\"}}").unwrap();
    let [raw] = Json::document(&writer.finish().unwrap(), ["v"], watch()).unwrap();
    let reply = ToolReply::parse("s", raw.unwrap(), watch()).unwrap();
    assert_eq!(text(&reply.legacy.unwrap().text().unwrap()), "old");
    let structured = reply.structured.unwrap();
    let mut out = SpoolWriter::new();
    structured.write_json(&mut out, watch()).unwrap();
    let (mut compact, mut exact) = (String::new(), String::new());
    out.finish().unwrap().reader().read_to_string(&mut compact).unwrap();
    structured.reader().read_to_string(&mut exact).unwrap();
    assert!(exact.starts_with("{ \"rows\" : [{ \"n\": 0 } , ") && exact.ends_with("] }"));
    assert!(compact == exact.replace(' ', ""));
}
