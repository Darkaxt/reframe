//! The one ordered transformation of content blocks, shared by tools and prompts. OpenClaude 2fb88b8
//! src/services/mcp/client.ts transformResultContent and persistBlobToTextBlock.
use super::output::{BlockWriter, PromptProjection};
use super::text::{active, displayable, identifier, sanitize, size};
use super::ImageBudget;
use crate::{
    files::resource_image,
    process::{
        frame::{
            json::{JsonBlob, JsonText, Watch},
            reply::Block,
        },
        resources::ResourceContentBody,
    },
    resource_store::{self, SavedResource},
    Session,
};
use serde_json::Value;

/// Enough of a type to choose the file extension and to name it. Parameters come last.
const TYPE: u64 = 512;
const TYPE_SHOWN: usize = 100;

/// Where decoded content comes from, which decides who may read it back.
#[derive(Clone, Copy)]
pub(super) struct Origin<'a> {
    pub(super) session: &'a Session,
    pub(super) server: &'a str,
    /// The qualified name of an ordinary tool. None for direct reads and prompts.
    pub(super) tool: Option<&'a str>,
}

fn mime(field: Option<&JsonText>) -> Result<String, String> {
    let text = field.map(|field| field.prefix(TYPE)).transpose();
    Ok(text.map_err(|e| e.into_string())?.unwrap_or_default().0)
}

fn is_image(mime: &str) -> bool {
    let essence = mime.split(';').next().unwrap_or_default().trim();
    ["image/jpeg", "image/png", "image/gif", "image/webp"]
        .iter()
        .any(|known| known.eq_ignore_ascii_case(essence))
}

/// Saves exact decoded bytes and says so. A failed save concerns only this item; cancellation ends everything.
pub(super) fn save(
    origin: Origin,
    mime_type: Option<&JsonText>,
    data: &JsonBlob,
) -> Result<(Option<SavedResource>, String), String> {
    let Origin { session, server, tool } = origin;
    let mime = mime(mime_type)?;
    let known = Some(mime.as_str()).filter(|mime| !mime.is_empty());
    let result = match tool {
        Some(tool) => resource_store::save_embedded_stream(session, data.reader(), known, server, tool),
        None => resource_store::save_stream(session, data.reader(), known, server),
    };
    active(&session.cancel)?;
    let shown: String = known.unwrap_or("unknown type").chars().take(TYPE_SHOWN).collect();
    let shown = displayable(&shown).replace(['\n', '\t'], " ");
    Ok(match result {
        Ok(saved) => {
            let note = format!(
                "Binary content ({shown}, {}) saved to {}. To view it, use Read with file_path={}",
                size(saved.bytes),
                saved.path.display(),
                saved.token
            );
            (Some(saved), note)
        }
        Err(error) => {
            let watch = Watch {
                cancel: &session.cancel,
                until: None,
            };
            let bytes = data.verify(watch).map_err(|e| e.into_string())?;
            let note = format!("Binary content ({shown}, {bytes} bytes) could not be saved to disk: {error}");
            (None, note)
        }
    })
}

/// Decoded size of the padded base64 in a block made by `resource_image::project`.
fn decoded(block: &Value) -> usize {
    let data = block["source"]["data"].as_str().unwrap_or_default();
    data.len() / 4 * 3 - (data.len() - data.trim_end_matches('=').len())
}

/// Where an image belongs in the converted result, preserving original message index and prompt role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImagePlacement {
    pub(crate) index: usize,
    pub(crate) role: Option<&'static str>,
}

/// A saved binary part, kept compactly so its path and Read token stay visible even after a long first text.
#[derive(Clone)]
pub(super) struct SavedBlob {
    pub(super) mime: String,
    pub(super) bytes: u64,
    pub(super) path: String,
    pub(super) token: String,
}

impl SavedBlob {
    pub(super) fn from_saved(mime: Option<&str>, saved: &SavedResource) -> Self {
        let shown: String = mime.unwrap_or("unknown type").chars().take(TYPE_SHOWN).collect();
        let shown = displayable(&shown).replace(['\n', '\t'], " ");
        Self {
            mime: shown,
            bytes: saved.bytes,
            path: saved.path.display().to_string(),
            token: saved.token.clone(),
        }
    }

    pub(super) fn display_note(&self) -> String {
        format!(
            "Saved blob ({}, {}): {} (Read file_path={})",
            self.mime,
            size(self.bytes),
            self.path,
            self.token
        )
    }
}

pub(super) struct Converter<'a> {
    pub(super) origin: Origin<'a>,
    pub(super) budget: &'a mut ImageBudget,
    pub(super) out: BlockWriter,
    pub(super) images: Vec<Value>,
    pub(super) image_placements: Vec<ImagePlacement>,
    pub(super) projection: PromptProjection,
    pub(super) saved_blobs: Vec<SavedBlob>,
}

impl Converter<'_> {
    /// One block becomes at most one text. An image leaves a numbered reference in its place, because images can
    /// only follow all text of a result.
    pub(super) fn block(&mut self, role: Option<&'static str>, block: &Block) -> Result<(), String> {
        let server = self.origin.server;
        let images_before = self.images.len();
        self.out.begin(role);
        match block {
            Block::Text(text) => self.clean(text)?,
            Block::Image { mime_type, data } => {
                self.out.text(&format!("[Image from {server}] "))?;
                self.image(Some(mime_type), data)?;
            }
            Block::Audio { mime_type, data } => {
                self.out.text(&format!("[Audio from {server}] "))?;
                self.binary(Some(mime_type), data)?;
            }
            Block::Resource(content) => {
                self.out.text(&format!("[Resource from {server} at "))?;
                self.uri(&content.uri)?;
                self.out.text("] ")?;
                match &content.body {
                    ResourceContentBody::Text(text) => self.clean(text)?,
                    ResourceContentBody::Blob(data) => {
                        let mime_type = content.mime_type.as_ref();
                        if is_image(&mime(mime_type)?) {
                            self.image(mime_type, data)?;
                        } else {
                            self.binary(mime_type, data)?;
                        }
                    }
                }
            }
            Block::Link(link) => {
                self.out.text(&format!("[Resource link from {server}: "))?;
                self.label(&link.name)?;
                self.out.text("] ")?;
                self.uri(&link.uri)?;
                if let Some(description) = link.description.as_ref().filter(|text| !text.is_empty()) {
                    self.out.text(" (")?;
                    self.label(description)?;
                    self.out.text(")")?;
                }
            }
        }
        if let Some(role) = role {
            if !self.out.is_fresh() {
                self.projection
                    .record(self.out.current_index(), role, self.images.len() > images_before);
            }
        }
        Ok(())
    }

    fn clean(&mut self, text: &JsonText) -> Result<(), String> {
        sanitize(text.reader(), &self.origin.session.cancel, |part| self.out.text(part))
    }

    /// Sanitized text on one line.
    fn label(&mut self, text: &JsonText) -> Result<(), String> {
        sanitize(text.reader(), &self.origin.session.cancel, |part| {
            self.out.text(&part.replace(char::is_control, " "))
        })
    }

    fn uri(&mut self, uri: &JsonText) -> Result<(), String> {
        identifier(uri.reader(), &self.origin.session.cancel, |part| self.out.text(part))
    }

    fn binary(&mut self, mime_type: Option<&JsonText>, data: &JsonBlob) -> Result<(), String> {
        let (saved, note) = save(self.origin, mime_type, data)?;
        if let Some(saved) = saved {
            let mime = mime(mime_type)?;
            let known = Some(mime.as_str()).filter(|m| !m.is_empty());
            self.saved_blobs.push(SavedBlob::from_saved(known, &saved));
        }
        self.out.text(&note)
    }

    /// The original is saved whatever becomes of the preview.
    fn image(&mut self, mime_type: Option<&JsonText>, data: &JsonBlob) -> Result<(), String> {
        let session = self.origin.session;
        let (saved, note) = save(self.origin, mime_type, data)?;
        if let Some(saved) = saved {
            let mime = mime(mime_type)?;
            let known = Some(mime.as_str()).filter(|m| !m.is_empty());
            self.saved_blobs.push(SavedBlob::from_saved(known, &saved));
        }
        let preview = if self.budget.images == 0 {
            Err("No image budget remains in this batch".into())
        } else {
            let provider = &session.provider.name;
            resource_image::project(data.reader(), provider, self.budget.bytes, &session.cancel)
        };
        active(&session.cancel)?;
        match preview {
            Ok(block) => {
                self.budget.images -= 1;
                self.budget.bytes = self.budget.bytes.saturating_sub(decoded(&block));
                self.images.push(block);
                self.image_placements.push(ImagePlacement {
                    index: self.out.current_index(),
                    role: self.out.current_role(),
                });
                let number = self.images.len();
                let where_attached = if self.out.current_role().is_some() {
                    "attached in this message"
                } else {
                    "attached after its text"
                };
                self.out
                    .text(&format!("Image {number} of this result, {where_attached}. "))?;
            }
            Err(error) => self.out.text(&format!("Image not attached: {error}. "))?,
        }
        self.out.text(&note)
    }
}
