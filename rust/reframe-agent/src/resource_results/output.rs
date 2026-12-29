//! From a complete result of any size to what the model, hooks and the user get. Thresholds as OpenClaude 2fb88b8
//! src/constants/toolLimits.ts and src/utils/toolResultStorage.ts.
use super::text::{active, displayable, prefix, quoted, size};
use super::Converted;
use crate::{
    process::frame::{Spool, SpoolWriter},
    resource_store, Session,
};
use serde_json::{json, Value};
use std::{
    fmt::Display,
    io::{Read, Write},
};

/// Inline up to this many UTF-16 units, saved above.
const INLINE: u64 = 50_000;
/// Still returned inline when saving failed. Larger results then fail openly.
const UNSAVED: u64 = 100_000;
/// Further texts of the same role continue the last block on a new line, so a request never has thousands of blocks.
/// Only a change of role still starts a message. Empty texts write nothing, so there are never more than characters.
const MAX_BLOCKS: usize = 1_000;
const PREVIEW: usize = 2_000;
/// Size of the readable start as a JSON string.
const HEAD: usize = 36_000;
/// Size of the whole hook value as JSON. A payload of 64 KiB also holds the input and the session fields.
const HOOK: usize = 40_000;

/// The longest start that takes at most `room` bytes inside a JSON string, and how many it takes.
fn cut(text: &str, room: usize) -> (&str, usize) {
    let mut cost = 0;
    for (index, c) in text.char_indices() {
        let size = match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
            '\0'..='\x1f' => 6,
            _ => c.len_utf8(),
        };
        if cost + size > room {
            return (&text[..index], cost);
        }
        cost += size;
    }
    (text, cost)
}

/// Text of an error that stays readable but cannot crowd out the rest.
pub(super) fn brief(text: &str) -> String {
    let (start, _) = cut(text, 500);
    if start.len() == text.len() {
        return text.to_owned();
    }
    format!("{start} [shortened]")
}

pub(super) fn storage(error: impl Display) -> String {
    format!("MCP temporary storage failed: {error}")
}

pub(super) fn put(out: &mut impl Write, text: &str) -> Result<(), String> {
    out.write_all(text.as_bytes()).map_err(storage)
}

pub(super) fn text_block(text: impl Into<String>) -> Value {
    json!({"type":"text","text":text.into()})
}

/// A complete result that can be read from its start any number of times.
pub(super) struct Body<'a> {
    /// Of the text alone, without JSON around it or line ends between joined blocks.
    units: u64,
    /// A JSON array of text blocks or of prompt messages. Otherwise the text itself.
    blocks: bool,
    open: Box<dyn Fn() -> Box<dyn Read + 'a> + 'a>,
}

impl<'a> Body<'a> {
    pub(super) fn text(units: u64, open: impl Fn() -> Box<dyn Read + 'a> + 'a) -> Self {
        Self {
            units,
            blocks: false,
            open: Box::new(open),
        }
    }

    /// Text this client wrote, usually JSON.
    pub(super) fn spool(spool: Spool) -> Self {
        Self::text(spool.utf16_units(), move || Box::new(spool.reader()))
    }

    /// Only for a result within the limits above.
    fn content(&self) -> Result<Vec<Value>, String> {
        let mut text = String::new();
        (self.open)().read_to_string(&mut text).map_err(storage)?;
        if self.blocks {
            return serde_json::from_str(&text).map_err(|e| e.to_string());
        }
        Ok(vec![text_block(text)])
    }
}

/// The readable start of a result, for hooks and display.
pub(super) struct Head {
    text: String,
    cost: usize,
    complete: bool,
}

impl Head {
    pub(super) fn new() -> Self {
        Self {
            text: String::new(),
            cost: 0,
            complete: true,
        }
    }

    pub(super) fn of(body: &Body) -> Result<Self, String> {
        let (text, complete) = prefix((body.open)(), HEAD)?;
        let mut head = Self::new();
        head.push(&text);
        head.complete &= complete;
        Ok(head)
    }

    fn push(&mut self, text: &str) {
        if !self.complete {
            return;
        }
        let (part, cost) = cut(text, HEAD - self.cost);
        self.cost += cost;
        self.text.push_str(part);
        self.complete = part.len() == text.len();
    }
}

/// Collects converted text blocks in order without holding them in memory.
pub(super) struct BlockWriter {
    spool: SpoolWriter,
    blocks: bool,
    head: Head,
    role: Option<&'static str>,
    /// Nothing of the current text has been written.
    fresh: bool,
    /// Blocks written so far. The last one stays open, with `last` as its role, until another starts.
    count: usize,
    last: Option<&'static str>,
    units: u64,
    visible: bool,
}

impl BlockWriter {
    /// `blocks` keeps the borders of several texts by writing JSON. A single text is stored as it is.
    pub(super) fn new(blocks: bool) -> Self {
        Self {
            spool: SpoolWriter::new(),
            blocks,
            head: Head::new(),
            role: None,
            fresh: true,
            count: 0,
            last: None,
            units: 0,
            visible: false,
        }
    }

    /// Starts a block, for a prompt with the role of its message. Without text nothing is written, as providers
    /// refuse empty blocks.
    pub(super) fn begin(&mut self, role: Option<&'static str>) {
        self.role = role;
        self.fresh = true;
    }

    fn start(&mut self) -> Result<(), String> {
        if self.count > 0 {
            self.head.push("\n");
        }
        if self.count >= MAX_BLOCKS && self.role == self.last {
            return put(&mut self.spool, "\\n");
        }
        if let Some(role) = self.role {
            self.head.push(&format!("{role}: "));
        }
        if self.blocks {
            if self.count == 0 {
                put(&mut self.spool, "[")?;
            } else {
                self.close()?;
                put(&mut self.spool, ",")?;
            }
            if let Some(role) = self.role {
                put(&mut self.spool, &format!("{{\"role\":\"{role}\",\"content\":["))?;
            }
            put(&mut self.spool, "{\"type\":\"text\",\"text\":\"")?;
        }
        self.last = self.role;
        self.count += 1;
        Ok(())
    }

    fn close(&mut self) -> Result<(), String> {
        put(&mut self.spool, if self.last.is_some() { "\"}]}" } else { "\"}" })
    }

    pub(super) fn text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        if self.fresh {
            self.fresh = false;
            self.start()?;
        }
        self.visible |= !text.trim().is_empty();
        self.units += text.encode_utf16().count() as u64;
        self.head.push(text);
        if self.blocks {
            return put(&mut self.spool, &quoted(text));
        }
        put(&mut self.spool, text)
    }

    /// None if there was nothing to see.
    pub(super) fn finish(mut self) -> Result<Option<(Body<'static>, Head)>, String> {
        if !self.visible {
            return Ok(None);
        }
        if self.blocks {
            self.close()?;
            put(&mut self.spool, "]")?;
        }
        let spool = self.spool.finish().map_err(storage)?;
        let body = Body {
            units: self.units,
            blocks: self.blocks,
            open: Box::new(move || Box::new(spool.reader())),
        };
        Ok(Some((body, self.head)))
    }
}

/// Everything known about one result before it is decided where its text goes.
pub(super) struct Draft<'a> {
    pub(super) body: Body<'a>,
    pub(super) head: Head,
    pub(super) images: Vec<Value>,
    /// If data of some servers is missing: `incomplete`, `failedServers` and `answeredServers`.
    pub(super) coverage: Option<Value>,
    pub(super) is_error: bool,
    /// The content is a list of messages instead of blocks.
    pub(super) messages: bool,
    /// Template lists are limited where they are read and never saved.
    pub(super) unlimited: bool,
}

impl<'a> Draft<'a> {
    pub(super) fn new(body: Body<'a>, head: Head) -> Self {
        Self {
            body,
            head,
            images: Vec::new(),
            coverage: None,
            is_error: false,
            messages: false,
            unlimited: false,
        }
    }

    /// `helper` and `servers` govern who may read a saved result back.
    pub(super) fn settle(self, session: &Session, helper: &str, servers: &[String]) -> Result<Converted, String> {
        active(&session.cancel)?;
        let mut is_error = self.is_error;
        // Filled at the end, when it is known how much room is left.
        let mut hook = json!({"text":"","shortened":true});
        let mut notes = Vec::new();
        let content = if self.unlimited || self.body.units <= INLINE {
            self.body.content()?
        } else {
            match resource_store::save_text_stream(session, (self.body.open)(), helper, servers) {
                Ok(saved) => {
                    let size = size(saved.bytes);
                    let path = saved.path.display();
                    notes.push(format!("Complete result ({size}) saved to {path}"));
                    hook["saved"] = json!({"path":saved.path,"readFilePath":saved.token,"bytes":saved.bytes});
                    let (preview, _) = prefix((self.body.open)(), PREVIEW)?;
                    self.instead(format!(
                        "<persisted-output>\nOutput too large ({size}). Complete output saved to: {path}\n\
                         To read all of it, use Read with file_path={} and continue at the byte offset each page \
                         names.\nPreview (first {} of {} bytes):\n{preview}\n...\n</persisted-output>",
                        saved.token,
                        preview.len(),
                        saved.bytes
                    ))
                }
                Err(error) => {
                    active(&session.cancel)?;
                    if self.body.units <= UNSAVED {
                        self.body.content()?
                    } else {
                        is_error = true;
                        let note = format!(
                            "The operation finished, but its result ({} characters) is too large to show and could \
                             not be saved: {}. Do not repeat side effects; request a smaller part.",
                            self.body.units,
                            brief(&error)
                        );
                        hook["error"] = json!(note);
                        notes.push(note.clone());
                        self.instead(note)
                    }
                }
            }
        };
        hook["isError"] = json!(is_error);
        let mut display = displayable(&self.head.text);
        if !self.head.complete {
            let shown = self.head.text.encode_utf16().count();
            notes.insert(0, format!("Display shortened: first {shown} characters"));
        }
        if !self.images.is_empty() {
            let types: Vec<_> = self.images.iter().map(|b| &b["source"]["media_type"]).collect();
            notes.push(format!("{} image(s) attached for the model", types.len()));
            hook["images"] = json!(types);
        }
        if let Some(coverage) = &self.coverage {
            notes.push(coverage_line(coverage));
            for (key, value) in coverage.as_object().into_iter().flatten() {
                hook[key.as_str()] = value.clone();
            }
        }
        let room = HOOK.saturating_sub(hook.to_string().len());
        let (text, _) = cut(&self.head.text, room);
        hook["shortened"] = json!(!self.head.complete || text.len() < self.head.text.len());
        hook["text"] = json!(text);
        for note in notes {
            display.push_str(&format!("\n[{}]", displayable(&note)));
        }
        Ok(Converted {
            content,
            images: self.images,
            is_error,
            hook,
            display,
        })
    }

    /// Content that stands for the result. What is missing from an incomplete one is always named in full.
    fn instead(&self, text: String) -> Vec<Value> {
        let mut blocks = Vec::new();
        if let Some(coverage) = &self.coverage {
            blocks.push(text_block(coverage.to_string()));
        }
        blocks.push(text_block(text));
        if self.messages {
            return vec![json!({"role":"user","content":blocks})];
        }
        blocks
    }
}

fn coverage_line(coverage: &Value) -> String {
    let lines = |key: &str, line: fn(&Value) -> String| -> String {
        let servers = coverage[key].as_array().into_iter().flatten();
        servers.map(line).collect::<Vec<_>>().join("; ")
    };
    let failed = lines("failedServers", |s| {
        format!("{} ({}): {}", field(s, "server"), field(s, "kind"), field(s, "message"))
    });
    let answered = lines("answeredServers", |s| {
        format!("{} ({})", field(s, "server"), s["count"])
    });
    if answered.is_empty() {
        return format!("No server answered. Failed servers: {failed}");
    }
    format!("Incomplete, failed servers: {failed}. Answered, with number of entries: {answered}")
}

fn field<'a>(server: &'a Value, key: &str) -> &'a str {
    server[key].as_str().unwrap_or_default()
}
