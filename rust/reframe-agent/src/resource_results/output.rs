//! From a complete result of any size to what the model, hooks and the user get. Thresholds as OpenClaude 2fb88b8
//! src/constants/toolLimits.ts and src/utils/toolResultStorage.ts.
use super::blocks::{ImagePlacement, SavedBlob};
use super::text::{active, displayable, prefix, quoted, size};
use super::Converted;
use crate::{
    process::frame::{Spool, SpoolWriter},
    resource_store, Session,
};
use serde_json::{json, Value};
use std::{
    fmt::Display,
    io::{Cursor, Read, Write},
};

/// Inline up to this many UTF-16 units, saved above.
const INLINE: u64 = 50_000;
/// Still returned inline when saving failed. Larger results then fail openly.
const UNSAVED: u64 = 100_000;
/// Further blocks of an ordinary tool reply continue the last block on a new line, so a request never has thousands
/// of tool blocks. Prompt messages are never coalesced so each source message keeps its own index.
const MAX_BLOCKS: usize = 1_000;
const PREVIEW: usize = 2_000;
/// Size of the readable start as a JSON string.
const HEAD: usize = 36_000;
/// Size of the whole hook value as JSON. A payload of 64 KiB also holds the input and the session fields.
const HOOK: usize = 40_000;
/// Maximum inline blob metadata rows before pointing to durable Read access for the full list.
const MAX_DISPLAY_BLOBS: usize = 8;
/// Byte budget for blob metadata lines in `display` and UI events.
// Leave space in the 4096-character client notice for the target, complete-result token and blob index.
const MAX_BLOB_META_BYTES: usize = 1_900;

fn preview_label(text: &str, limit: usize) -> String {
    let (start, clipped) = truncate_utf8(text, limit);
    if clipped {
        format!("{start}… [shortened]")
    } else {
        start.to_owned()
    }
}
/// Maximum size of `Converted::display` (safely inside `command.rs`'s 60 KiB local display cap).
const MAX_DISPLAY_BYTES: usize = 48 * 1024;
/// Maximum body preview bytes carried in structured `meta["body"]` for UI status events.
const MAX_EVENT_BODY: usize = 4_096;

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

    /// Index of the current message/block (0-based) once at least one character has been written to it.
    pub(super) fn current_index(&self) -> usize {
        self.count.saturating_sub(1)
    }

    pub(super) fn current_role(&self) -> Option<&'static str> {
        self.role
    }

    pub(super) fn is_fresh(&self) -> bool {
        self.fresh
    }

    fn start(&mut self) -> Result<(), String> {
        if self.count > 0 {
            self.head.push("\n");
        }
        if self.role.is_none() && self.count >= MAX_BLOCKS {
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

#[derive(Clone, Copy)]
struct Gap {
    start: usize,
    end: usize,
    first_role: &'static str,
    last_role: &'static str,
    has_user: bool,
    has_assistant: bool,
}

impl Gap {
    fn single(index: usize, role: &'static str) -> Self {
        Self {
            start: index,
            end: index,
            first_role: role,
            last_role: role,
            has_user: role == "user",
            has_assistant: role == "assistant",
        }
    }

    fn extend(&mut self, index: usize, role: &'static str) {
        self.end = index;
        self.last_role = role;
        if role == "user" {
            self.has_user = true;
        } else {
            self.has_assistant = true;
        }
    }
}

#[derive(Clone, Copy)]
enum PromptSlot {
    Gap(Gap),
    Image { index: usize, role: &'static str },
}

/// Bounded source-indexed structure of a prompt, storing only retained-image anchors and
/// compressed summaries of intervening non-image gaps (at most `2 * images + 1` entries).
#[derive(Default)]
pub(super) struct PromptProjection {
    slots: Vec<PromptSlot>,
}

impl PromptProjection {
    pub(super) fn record(&mut self, index: usize, role: &'static str, has_image: bool) {
        if has_image {
            self.slots.push(PromptSlot::Image { index, role });
            return;
        }
        match self.slots.last_mut() {
            Some(PromptSlot::Gap(gap)) => gap.extend(index, role),
            _ => self.slots.push(PromptSlot::Gap(Gap::single(index, role))),
        }
    }

    /// Projects a persisted or unsaved-error prompt without moving any retained image across
    /// source message or role boundaries. Places `notice` (saved reference + bounded preview, or
    /// error note) once without duplicating it, and remaps `placements` to projected indices.
    fn project(&self, notice: String, saved_token: Option<&str>, placements: &mut [ImagePlacement]) -> Vec<Value> {
        if placements.is_empty() {
            return vec![json!({"role":"user","content":[text_block(notice)]})];
        }
        let mut messages = Vec::new();
        let mut notice = Some(notice);
        let mut index_map: Vec<(usize, usize)> = Vec::with_capacity(placements.len());
        let reference = match saved_token {
            Some(token) => format!("full prompt in saved output (Read file_path={token})"),
            None => "full prompt could not be saved (see error notice above)".to_owned(),
        };
        for slot in &self.slots {
            match *slot {
                PromptSlot::Gap(gap) => {
                    if !(gap.has_user && gap.has_assistant) {
                        let text = notice.take().unwrap_or_else(|| {
                            let label = if gap.start == gap.end {
                                format!("Prompt message {} ({})", gap.start + 1, gap.first_role)
                            } else {
                                format!("Prompt messages {}–{} ({})", gap.start + 1, gap.end + 1, gap.first_role)
                            };
                            format!("[{label} omitted from shortened projection; {reference}]")
                        });
                        messages.push(json!({"role":gap.first_role,"content":[text_block(text)]}));
                    } else {
                        let roles: Vec<&'static str> = if gap.first_role != gap.last_role {
                            vec![gap.first_role, gap.last_role]
                        } else {
                            let other = if gap.first_role == "user" { "assistant" } else { "user" };
                            vec![gap.first_role, other, gap.last_role]
                        };
                        for (pos, &role) in roles.iter().enumerate() {
                            let text = notice.take().unwrap_or_else(|| {
                                let part = match (roles.len(), pos) {
                                    (_, 0) => "starting",
                                    (len, p) if p + 1 == len => "ending",
                                    _ => "including",
                                };
                                format!(
                                    "[Prompt messages {}–{} ({part} {role}, mixed roles) omitted from shortened projection; {reference}]",
                                    gap.start + 1,
                                    gap.end + 1
                                )
                            });
                            messages.push(json!({"role":role,"content":[text_block(text)]}));
                        }
                    }
                }
                PromptSlot::Image { index, role } => {
                    let projected_index = messages.len();
                    index_map.push((index, projected_index));
                    let text = notice.take().unwrap_or_else(|| {
                        format!(
                            "[Prompt message {} ({role}) shortened; retained image attached in this message; {reference}]",
                            index + 1
                        )
                    });
                    messages.push(json!({"role":role,"content":[text_block(text)]}));
                }
            }
        }
        if let Some(leftover) = notice {
            messages.push(json!({"role":"user","content":[text_block(leftover)]}));
        }
        for placement in placements.iter_mut() {
            if let Some(&(_, projected_index)) = index_map.iter().find(|&&(src, _)| src == placement.index) {
                placement.index = projected_index;
            }
        }
        messages
    }
}

/// Everything known about one result before it is decided where its text goes.
pub(super) struct Draft<'a> {
    pub(super) body: Body<'a>,
    pub(super) head: Head,
    pub(super) images: Vec<Value>,
    pub(super) image_placements: Vec<ImagePlacement>,
    pub(super) prompt_projection: PromptProjection,
    pub(super) saved_blobs: Vec<SavedBlob>,
    /// Display-only operation and requested target header (e.g. `ReadMcpResourceTool docs fixture:a`).
    pub(super) header: Option<String>,
    /// Display-only empty-read marker when `contents` is empty.
    pub(super) empty_note: Option<String>,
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
            image_placements: Vec::new(),
            prompt_projection: PromptProjection::default(),
            saved_blobs: Vec::new(),
            header: None,
            empty_note: None,
            coverage: None,
            is_error: false,
            messages: false,
            unlimited: false,
        }
    }

    /// `helper` and `servers` govern who may read a saved result back.
    pub(super) fn settle(mut self, session: &Session, helper: &str, servers: &[String]) -> Result<Converted, String> {
        active(&session.cancel)?;
        let mut is_error = self.is_error;
        let mut saved_token: Option<String> = None;
        // Filled at the end, when it is known how much room is left.
        let mut hook = json!({"text":"","shortened":true});
        let mut meta = json!({});
        let mut notes = Vec::new();
        let mut header_block = String::new();
        if let Some(header) = &self.header {
            header_block = preview_label(&displayable(header), 768);
            meta["header"] = json!(header_block);
        }
        if let Some(empty_note) = &self.empty_note {
            notes.push(empty_note.clone());
            meta["empty"] = json!(true);
        }
        if let Some(coverage) = &self.coverage {
            let line = coverage_line(coverage);
            meta["coverage"] = json!(line);
            notes.push(line);
            for (key, value) in coverage.as_object().into_iter().flatten() {
                hook[key.as_str()] = value.clone();
            }
        }
        let content = if self.unlimited || self.body.units <= INLINE {
            self.body.content()?
        } else {
            match resource_store::save_text_stream(session, (self.body.open)(), helper, servers) {
                Ok(saved) => {
                    let size = size(saved.bytes);
                    let path = saved.path.display();
                    let shown_path = preview_label(&path.to_string(), 640);
                    notes.push(format!(
                        "Complete result ({size}) saved to {shown_path} (Read file_path={})",
                        saved.token
                    ));
                    let saved_json = json!({"path":saved.path,"readFilePath":saved.token,"bytes":saved.bytes});
                    hook["saved"] = saved_json.clone();
                    meta["saved"] = saved_json;
                    meta["saved"]["path"] = json!(shown_path);
                    saved_token = Some(saved.token.clone());
                    let (preview, _) = prefix((self.body.open)(), PREVIEW)?;
                    let notice = format!(
                        "<persisted-output>\nOutput too large ({size}). Complete output saved to: {path}\n\
                         To read all of it, use Read with file_path={} and continue at the byte offset each page \
                         names.\nPreview (first {} of {} bytes):\n{preview}\n...\n</persisted-output>",
                        saved.token,
                        preview.len(),
                        saved.bytes
                    );
                    self.replace(notice, saved_token.as_deref())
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
                        meta["error"] = json!(note);
                        notes.push(note.clone());
                        self.replace(note, None)
                    }
                }
            }
        };
        hook["isError"] = json!(is_error);
        if !self.images.is_empty() {
            let types: Vec<_> = self.images.iter().map(|b| &b["source"]["media_type"]).collect();
            notes.push(format!("{} image(s) attached for the model", types.len()));
            hook["images"] = json!(types);
            meta["images"] = json!(types.len());
        }
        if !self.saved_blobs.is_empty() {
            let mut blobs_json = Vec::new();
            let mut blob_bytes = 0usize;
            for blob in &self.saved_blobs {
                let note = blob.display_note();
                if blobs_json.len() >= MAX_DISPLAY_BLOBS || blob_bytes + note.len() > MAX_BLOB_META_BYTES {
                    break;
                }
                blob_bytes += note.len();
                notes.push(note);
                blobs_json.push(json!({
                    "mimeType": blob.mime,
                    "bytes": blob.bytes,
                    "path": blob.path,
                    "readFilePath": blob.token,
                }));
            }
            if !blobs_json.is_empty() {
                meta["blobs"] = Value::Array(blobs_json);
            }
            let omitted = self.saved_blobs.len() - meta["blobs"].as_array().map_or(0, Vec::len);
            if omitted > 0 {
                // Prefer the already-saved full result (which contains every blob path and Read token);
                // otherwise persist a compact blob index so overflow metadata still has durable Read access.
                let overflow_token = match &saved_token {
                    Some(token) => Some(token.clone()),
                    None => {
                        let index_text: String = self
                            .saved_blobs
                            .iter()
                            .map(SavedBlob::display_note)
                            .collect::<Vec<_>>()
                            .join("\n");
                        resource_store::save_text_stream(session, Cursor::new(index_text.into_bytes()), helper, servers)
                            .ok()
                            .map(|saved| saved.token)
                    }
                };
                meta["blobsOmitted"] = json!(omitted);
                if let Some(token) = overflow_token {
                    meta["blobsReadFilePath"] = json!(token);
                    notes.push(format!(
                        "... and {omitted} more saved blob(s); full list in Read file_path={token}"
                    ));
                } else {
                    notes.push(format!(
                        "... and {omitted} more saved blob(s); all paths and Read tokens are in the result"
                    ));
                }
            }
        }
        let body_display = displayable(&self.head.text);
        for note in &notes {
            if !header_block.is_empty() {
                header_block.push('\n');
            }
            header_block.push_str(&format!("[{}]", displayable(note)));
        }
        let body_room = MAX_DISPLAY_BYTES.saturating_sub(header_block.len() + 96);
        let (shown_body, body_clipped) = truncate_utf8(&body_display, body_room);
        let display_shortened = !self.head.complete || body_clipped;
        if display_shortened {
            let shown = shown_body.encode_utf16().count();
            if !header_block.is_empty() {
                header_block.push('\n');
            }
            header_block.push_str(&format!("[Display shortened: first {shown} characters]"));
            meta["shortened"] = json!(true);
        }
        let room = HOOK.saturating_sub(hook.to_string().len());
        let (text, _) = cut(&self.head.text, room);
        hook["shortened"] = json!(!self.head.complete || text.len() < self.head.text.len());
        hook["text"] = json!(text);
        let mut display = header_block;
        if !shown_body.is_empty() {
            if !display.is_empty() {
                display.push('\n');
            }
            display.push_str(shown_body);
        }
        let (event_body, event_clipped) = truncate_utf8(&body_display, MAX_EVENT_BODY);
        if event_clipped {
            meta["shortened"] = json!(true);
        }
        meta["body"] = json!(event_body);
        Ok(Converted {
            content,
            images: self.images,
            image_placements: self.image_placements,
            is_error,
            hook,
            display,
            meta,
        })
    }

    /// Content that stands for the result. Prompts keep a bounded source-indexed projection with
    /// intervening role markers so retained images stay in their original message and role.
    fn replace(&mut self, text: String, saved_token: Option<&str>) -> Vec<Value> {
        if self.messages {
            return self
                .prompt_projection
                .project(text, saved_token, &mut self.image_placements);
        }
        let mut blocks = Vec::new();
        if let Some(coverage) = &self.coverage {
            blocks.push(text_block(coverage.to_string()));
        }
        blocks.push(text_block(text));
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

pub(crate) fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}
