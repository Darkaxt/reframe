//! Filtered large tool results: OpenClaude 2fb88b8 src/utils/toolResultStorage.ts.
//! Read uses a virtual session capability, not a bypass for arbitrary paths outside the workspace.
use super::*;
use crate::{files, vault};
use std::{fs, io::Write};
use uuid::Uuid;
const PREFIX: &str = "lsp-result:";
const MAX: usize = 17 * 1024 * 1024;

fn directory(session: &Session, create: bool) -> Result<PathBuf> {
    let root = session.transcript.parent().ok_or("Missing session storage")?;
    document::plain(root)?;
    let mut dir = root.to_path_buf();
    for component in ["tool-results", &session.history.id.to_string()] {
        dir.push(component);
        if create {
            match fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err("Cannot create session result directory".into()),
            }
        }
        if !files::existing(root, &dir)?.is_dir() {
            return Err("Invalid result directory".into());
        }
    }
    Ok(dir)
}

fn preview(text: &str, budget: usize) -> &str {
    &text[..text.floor_char_boundary(text.len().min(budget))]
}

pub(super) fn retain(session: &Session, response: Value) -> Result<Value> {
    let text = response.as_str().ok_or("Expected LSP text result")?;
    if text.encode_utf16().count() <= 50000 && text.len() <= 65536 && response.to_string().len() <= 65536 {
        return Ok(response);
    }
    let dir = directory(session, true)?;
    let id = Uuid::new_v4();
    let mut plain = format!("{}\n{id}\n{text}", session.history.id).into_bytes();
    let encrypted = vault::crypt(&mut plain, true);
    plain.fill(0);
    let encrypted = encrypted?;
    if encrypted.len() > MAX {
        return Err("LSP result exceeds storage budget".into());
    }
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|_| "Cannot prepare LSP result")?;
    file.write_all(&encrypted)
        .and_then(|_| file.as_file().sync_all())
        .map_err(|_| "Could not save LSP result")?;
    file.persist_noclobber(dir.join(id.to_string()))
        .map_err(|_| "Could not publish LSP result")?;
    Ok(json!(format!("Large LSP result ({} bytes). Read file_path={PREFIX}{id} with one-based line offset and limit.\nPreview:\n{}\n[preview only]",text.len(),preview(text,2000))))
}

impl Session {
    pub(crate) fn language_hook(&self, payload: &Value, response: &Value) -> Value {
        let mut projection = response.clone();
        let envelope = self.hook_payload(payload.clone()).to_string().len() + 256;
        let budget = crate::process::INPUT.saturating_sub(envelope);
        if projection.to_string().len() > budget {
            let text = response["result"].as_str().unwrap_or_default();
            projection["result"] = Value::Null;
            projection["previewOnly"] = json!(true);
            projection["resultBytes"] = json!(text.len());
            let available = budget.saturating_sub(projection.to_string().len());
            projection["result"] = json!(preview(text, 2000.min(available / 6)));
        }
        projection
    }

    pub(crate) fn project_language(
        ui: &mut dyn Ui,
        content: &mut Value,
        metadata: &mut Value,
        id: &Value,
        child: bool,
    ) -> Result<()> {
        if content.is_object() {
            let body = content["result"].take();
            let text = format!(
                "{}\n{}\n{}",
                content["heading"].as_str().unwrap_or_default(),
                content["summary"].as_str().unwrap_or_default(),
                body.as_str().unwrap_or_default()
            );
            ui.status(json!({"kind":"lsp_result","text":text,"metadata":content}))?;
            if !child {
                metadata[id.as_str().ok_or("Missing tool ID")?] = content.take();
            }
            *content = body;
        } else {
            ui.status(json!({"kind":"lsp_result","text":content}))?;
        }
        Ok(())
    }
    pub(crate) fn read_lsp_result(&self, input: &Value) -> Option<Result<Value>> {
        let token = input["file_path"].as_str()?.strip_prefix(PREFIX)?;
        Some(self.read_page(token, input))
    }
    fn read_page(&self, token: &str, input: &Value) -> Result<Value> {
        if !self.lsp_permitted() || self.catalog().is_err() {
            return Err("LSP result access denied".into());
        }
        let id = Uuid::parse_str(token).map_err(|_| "Invalid LSP result identifier")?;
        if id.to_string() != token {
            return Err("Invalid LSP result identifier".into());
        }
        let mut bytes =
            files::bytes(&directory(self, false)?.join(token), MAX).map_err(|_| "No such result in this session")?;
        let plain = vault::crypt(&mut bytes, false)?;
        let text = std::str::from_utf8(&plain)
            .ok()
            .and_then(|s| s.strip_prefix(&format!("{}\n{id}\n", self.history.id)))
            .ok_or("Result belongs to another session")?;
        let positive = |k: &str, default: u64| {
            input
                .get(k)
                .filter(|v| !v.is_null())
                .map_or(Some(default), Value::as_u64)
                .filter(|n| *n > 0)
                .ok_or("Expected positive page offset and limit")
        };
        let start = positive("offset", 1)? as usize;
        let count = positive("limit", 2000)?.min(2000) as usize;
        let mut out = String::new();
        // A single minified hover can exceed a page. Number bounded display rows
        // so a continuation never loses the tail of an exceptionally long line.
        let rows = text.lines().flat_map(|line| {
            let mut next = Some(line);
            std::iter::from_fn(move || {
                let rest = next.take()?;
                let part = preview(rest, 16000);
                if part.len() < rest.len() {
                    next = Some(&rest[part.len()..]);
                }
                Some(part)
            })
        });
        let mut serialized = 0;
        for (i, line) in rows.enumerate().skip(start - 1) {
            let cost = serde_json::to_string(line).map_err(|_| "Invalid result text")?.len() + 32;
            if i - (start - 1) >= count || serialized + cost > 56000 && !out.is_empty() {
                out.push_str(&format!("[continue with offset {}]", i + 1));
                break;
            }
            serialized += cost;
            out.push_str(&format!("{}\t{}\n", i + 1, line));
        }
        Ok(Value::String(out))
    }
}
