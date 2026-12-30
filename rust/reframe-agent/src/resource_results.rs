//! Typed MCP replies to bounded results for the model, hooks and the user (#386 R5–R8, R13, R15).
//! Adapted from https://github.com/Twigpine/openclaude at 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78:
//! src/services/mcp/client.ts, src/tools/{ReadMcpResource,ListMcpResources,ListMcpResourceTemplates}Tool.
//!
//! Nothing here talks to a server or decides a permission. The caller has authorized and completed the call:
//! `tool`, `prompt`, `read`, `list` and `templates` each take its typed reply. `Err` means cancelled, or that no
//! truthful result exists; a server's own error is a normal result with `is_error`.
//!
//! No reply is built in memory. Text above 50,000 UTF-16 units is saved in full and replaced by a preview with its
//! `Read` token. Decoded files are saved one by one, and base64 appears nowhere except in `Converted::images`.
use crate::{
    process::{
        frame::{
            json::{Json, Watch},
            reply::{PromptReply, ToolReply},
            SpoolWriter,
        },
        resources::{
            template_to_json, ListResourcesOutput, ListTemplatesOutput, ReadResourceOutput, ResourceContentBody,
            ServerCount, ServerFailure,
        },
    },
    Session,
};
use serde_json::{json, Value};
use std::{
    io::{Cursor, Read},
    slice,
};
mod blocks;
mod legacy;
mod output;
mod text;
use blocks::{Converter, ImagePlacement, Origin, SavedBlob};
use output::{brief, put, storage, truncate_utf8, BlockWriter, Body, Draft, Head, PromptProjection};
#[cfg(test)]
mod tests;

const READ: &str = "ReadMcpResourceTool";
const LIST: &str = "ListMcpResourcesTool";
const NO_RESOURCES: &str = "No resources found. MCP servers may still provide tools even if they have no resources.";

/// What the images of a whole tool batch may still use. Each attached image is subtracted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImageBudget {
    /// Decoded bytes.
    pub(crate) bytes: usize,
    pub(crate) images: usize,
}

/// Not `Debug`, because `images` holds base64.
pub(crate) struct Converted {
    /// The complete result as text blocks for the model, or a preview of the saved one. Never empty. For a prompt
    /// these are messages with `role` and `content` instead.
    pub(crate) content: Vec<Value>,
    /// Image blocks in the order in which the text refers to them. Append them to `content` for
    /// `Attachments::collect_read`, or for a prompt assemble via `take_prompt_messages`.
    pub(crate) images: Vec<Value>,
    /// Exact message/block index in `content` and original role for each image in `images`.
    pub(crate) image_placements: Vec<ImagePlacement>,
    pub(crate) is_error: bool,
    /// For `tool_response`: `text`, `shortened`, `isError` and, where they apply, `saved`, `images` (types only),
    /// `error` (a result that could be neither saved nor shown), `incomplete`, `failedServers` and
    /// `answeredServers`. About 40,000 bytes of JSON at most, also for an error.
    pub(crate) hook: Value,
    /// Readable text for either client with control characters escaped, essential metadata first (<= 48 KiB).
    pub(crate) display: String,
    /// Compact structured display metadata (header, empty, coverage, saved, blobs, images, shortened, body) for UI notices.
    pub(crate) meta: Value,
}

impl Converted {
    /// Compact display string bounded for host `resource_result` status events (essential metadata first, <= 8 KiB).
    pub(crate) fn event_display(&self) -> String {
        let (part, clipped) = truncate_utf8(&self.display, 8 * 1024);
        if clipped {
            format!("{part}\n[Display shortened]")
        } else {
            part.to_owned()
        }
    }

    /// Assembles prompt messages with retained images attached at their exact source/projected message index and role.
    /// Every permitted prompt caller uses this one shared rule so shortening never moves an image across message or
    /// role boundaries.
    pub(crate) fn take_prompt_messages(&mut self) -> Vec<Value> {
        let mut messages = std::mem::take(&mut self.content);
        let placements = std::mem::take(&mut self.image_placements);
        let images = std::mem::take(&mut self.images);
        for (placement, image) in placements.into_iter().zip(images) {
            let role = placement.role.unwrap_or("user");
            if let Some(blocks) = messages
                .get_mut(placement.index)
                .filter(|message| message["role"] == role)
                .and_then(|message| message["content"].as_array_mut())
            {
                blocks.push(image);
            } else {
                messages.push(json!({"role": role, "content": [image]}));
            }
        }
        messages
    }
}

fn watch(session: &Session) -> Watch<'_> {
    Watch {
        cancel: &session.cancel,
        until: None,
    }
}

/// `name` is the qualified `mcp__<server>__<tool>` that was dispatched. It governs reading saved content back.
pub(crate) fn tool(
    session: &Session,
    name: &str,
    reply: &ToolReply,
    budget: &mut ImageBudget,
) -> Result<Converted, String> {
    let watch = watch(session);
    let origin = Origin {
        session,
        server: &reply.server,
        tool: Some(name),
    };
    let mut draft = if let Some(value) = &reply.legacy {
        let mut out = BlockWriter::new(false);
        legacy::string(value, &mut out, watch)?;
        finish(out, empty(name))?
    } else if let Some(value) = &reply.structured {
        json_draft(value, watch)?
    } else {
        let [content] = reply.raw().fields(["content"], watch).map_err(|e| e.into_string())?;
        if content.is_none() {
            return Err(format!("{name}: unexpected MCP response format"));
        }
        let mut converter = Converter {
            origin,
            budget,
            out: BlockWriter::new(reply.blocks(watch).take(2).count() > 1),
            images: Vec::new(),
            image_placements: Vec::new(),
            projection: PromptProjection::default(),
            saved_blobs: Vec::new(),
        };
        for block in reply.blocks(watch) {
            converter.block(None, &block.map_err(|e| e.into_string())?)?;
        }
        let mut draft = finish(converter.out, empty(name))?;
        draft.images = converter.images;
        draft.image_placements = converter.image_placements;
        draft.saved_blobs = converter.saved_blobs;
        draft
    };
    draft.header = Some(name.to_owned());
    draft.is_error = reply.is_error;
    draft.settle(session, name, slice::from_ref(&reply.server))
}

/// `Converted::content` is a list of messages that keep their roles. Saved content is governed like a direct read.
pub(crate) fn prompt(session: &Session, reply: &PromptReply, budget: &mut ImageBudget) -> Result<Converted, String> {
    let mut converter = Converter {
        origin: Origin {
            session,
            server: &reply.server,
            tool: None,
        },
        budget,
        out: BlockWriter::new(true),
        images: Vec::new(),
        image_placements: Vec::new(),
        projection: PromptProjection::default(),
        saved_blobs: Vec::new(),
    };
    for message in reply.messages(watch(session)) {
        let message = message.map_err(|e| e.into_string())?;
        // The parser accepts only these two.
        let role = match message.role.as_str() {
            "assistant" => "assistant",
            _ => "user",
        };
        converter.block(Some(role), &message.content)?;
    }
    let mut draft = match converter.out.finish()? {
        Some((body, head)) => Draft::new(body, head),
        None => {
            let mut out = BlockWriter::new(true);
            out.begin(Some("user"));
            out.text(&format!("(MCP prompt from {} has no content)", reply.server))?;
            let (body, head) = out.finish()?.ok_or("Empty MCP prompt")?;
            Draft::new(body, head)
        }
    };
    draft.images = converter.images;
    draft.image_placements = converter.image_placements;
    draft.prompt_projection = converter.projection;
    draft.saved_blobs = converter.saved_blobs;
    draft.messages = true;
    draft.settle(session, READ, slice::from_ref(&reply.server))
}

/// A direct read: exact URI, type and text of every part in order. Blobs are saved and named in their part.
pub(crate) fn read(session: &Session, requested_uri: &str, output: &ReadResourceOutput) -> Result<Converted, String> {
    let watch = watch(session);
    let cancel = &session.cancel;
    let origin = Origin {
        session,
        server: &output.server,
        tool: None,
    };
    let mut out = SpoolWriter::new();
    let mut saved_blobs = Vec::new();
    let mut count = 0usize;
    put(&mut out, "{\"contents\":[")?;
    for (index, item) in output.contents.iter(watch).enumerate() {
        count += 1;
        let item = item.map_err(|e| e.into_string())?;
        put(&mut out, if index == 0 { "{\"uri\":" } else { ",{\"uri\":" })?;
        item.uri.write_json(&mut out, watch).map_err(|e| e.into_string())?;
        if let Some(mime) = &item.mime_type {
            put(&mut out, ",\"mimeType\":")?;
            mime.write_json(&mut out, watch).map_err(|e| e.into_string())?;
        }
        match &item.body {
            ResourceContentBody::Text(text) => {
                put(&mut out, ",\"text\":")?;
                text.write_json(&mut out, watch).map_err(|e| e.into_string())?;
            }
            ResourceContentBody::Blob(data) => {
                let (saved, note) = blocks::save(origin, item.mime_type.as_ref(), data)?;
                if let Some(saved) = saved {
                    let mime_text = item
                        .mime_type
                        .as_ref()
                        .map(|m| m.prefix(512).map(|(s, _)| s))
                        .transpose()
                        .map_err(|e| e.into_string())?
                        .unwrap_or_default();
                    let known = Some(mime_text.as_str()).filter(|m| !m.is_empty());
                    saved_blobs.push(SavedBlob::from_saved(known, &saved));
                    let path = json!(saved.path);
                    let token = json!(saved.token);
                    let fields = format!(
                        ",\"blobSavedTo\":{path},\"readFilePath\":{token},\"size\":{}",
                        saved.bytes
                    );
                    put(&mut out, &fields)?;
                }
                let source = format!("[Resource from {} at ", output.server);
                put(&mut out, &format!(",\"text\":\"{}", text::quoted(&source)))?;
                text::identifier(item.uri.reader(), cancel, |part| put(&mut out, &text::quoted(part)))?;
                put(&mut out, &format!("] {}\"", text::quoted(&note)))?;
            }
        }
        put(&mut out, "}")?;
    }
    put(&mut out, "]}")?;
    let body = Body::spool(out.finish().map_err(storage)?);
    let head = Head::of(&body)?;
    let mut draft = Draft::new(body, head);
    draft.header = Some(format!("{READ} {} {requested_uri}", output.server));
    if count == 0 {
        draft.empty_note = Some("No content returned".into());
    }
    draft.saved_blobs = saved_blobs;
    draft.settle(session, READ, slice::from_ref(&output.server))
}

/// All rows of every server that answered. With failures the array is wrapped, inline and in the saved file alike:
/// `{"incomplete":true,"failedServers":[{server,kind,message}],"answeredServers":[{server,count}],"resources":[..]}`.
/// It is an error only if no server answered.
pub(crate) fn list(
    session: &Session,
    requested_server: Option<&str>,
    output: &ListResourcesOutput,
) -> Result<Converted, String> {
    let rows = &output.resources;
    let coverage = coverage(&output.answered, &output.failures);
    let body = if rows.is_empty() && coverage.is_none() {
        fixed(NO_RESOURCES.into())
    } else {
        let (start, end) = around(coverage.as_ref(), "resources");
        let units = rows.utf16_units() + (start.encode_utf16().count() + end.len()) as u64;
        Body::text(units, move || {
            let start = Cursor::new(start.clone().into_bytes());
            Box::new(start.chain(rows.json()).chain(end.as_bytes()))
        })
    };
    let head = Head::of(&body)?;
    let mut draft = Draft::new(body, head);
    draft.header = Some(match requested_server {
        Some(server) => format!("{LIST} (server: {server})"),
        None => format!("{LIST} (all servers)"),
    });
    draft.coverage = coverage;
    draft.is_error = none_answered(&output.answered, &output.failures);
    // A saved list closes when any server it speaks about is denied, also one that failed or had nothing.
    let answered = output.answered.iter().map(|server| &server.server);
    let failed = output.failures.iter().map(|failure| &failure.server);
    let servers: Vec<String> = answered.chain(failed).cloned().collect();
    draft.settle(session, LIST, &servers)
}

/// Like `list`, with `resourceTemplates`. The size is limited where the list is read, so it is always inline.
pub(crate) fn templates(
    session: &Session,
    requested_server: Option<&str>,
    output: &ListTemplatesOutput,
) -> Result<Converted, String> {
    let coverage = coverage(&output.answered, &output.failures);
    let (start, end) = around(coverage.as_ref(), "resourceTemplates");
    let rows: Vec<Value> = output.templates.iter().map(template_to_json).collect();
    let body = fixed(format!("{start}{}{end}", Value::Array(rows)));
    let head = Head::of(&body)?;
    let mut draft = Draft::new(body, head);
    draft.header = Some(match requested_server {
        Some(server) => format!("ListMcpResourceTemplatesTool (server: {server})"),
        None => "ListMcpResourceTemplatesTool (all servers)".into(),
    });
    draft.coverage = coverage;
    draft.is_error = none_answered(&output.answered, &output.failures);
    draft.unlimited = true;
    draft.settle(session, "ListMcpResourceTemplatesTool", &[])
}

fn empty(name: &str) -> String {
    format!("({name} completed with no output)")
}

fn fixed<'a>(text: String) -> Body<'a> {
    let units = text.encode_utf16().count() as u64;
    Body::text(units, move || Box::new(Cursor::new(text.clone().into_bytes())))
}

fn finish(out: BlockWriter, note: String) -> Result<Draft<'static>, String> {
    let (body, head) = match out.finish()? {
        Some(result) => result,
        None => {
            let body = fixed(note);
            let head = Head::of(&body)?;
            (body, head)
        }
    };
    Ok(Draft::new(body, head))
}

/// Structured content as compact JSON.
fn json_draft(value: &Json, watch: Watch) -> Result<Draft<'static>, String> {
    let mut out = SpoolWriter::new();
    value.write_json(&mut out, watch).map_err(|e| e.into_string())?;
    let body = Body::spool(out.finish().map_err(storage)?);
    let head = Head::of(&body)?;
    Ok(Draft::new(body, head))
}

fn none_answered(answered: &[ServerCount], failures: &[ServerFailure]) -> bool {
    answered.is_empty() && !failures.is_empty()
}

/// What is known about the servers if some failed. `Extensions::open` accepts 8 servers with names up to 64 bytes,
/// so with short messages this stays small.
fn coverage(answered: &[ServerCount], failures: &[ServerFailure]) -> Option<Value> {
    if failures.is_empty() {
        return None;
    }
    let failed: Vec<_> = failures
        .iter()
        .map(|f| json!({"server":f.server,"kind":f.kind.label(),"message":brief(&f.message)}))
        .collect();
    let answered: Vec<_> = answered
        .iter()
        .map(|s| json!({"server":s.server,"count":s.count}))
        .collect();
    Some(json!({"incomplete":true,"failedServers":failed,"answeredServers":answered}))
}

/// What stands before and after the rows, so that they become one more field of `coverage`.
fn around(coverage: Option<&Value>, key: &str) -> (String, &'static str) {
    let Some(coverage) = coverage else {
        return (String::new(), "");
    };
    let mut start = coverage.to_string();
    start.pop();
    start.push_str(&format!(",\"{key}\":"));
    (start, "}")
}
