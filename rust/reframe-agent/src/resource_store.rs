//! MCP resource content and complete tool output: OpenClaude 2fb88b8 src/utils/{mcpOutputStorage,toolResultStorage}.ts.
//! The user gets the exact bytes as an ordinary file. The model gets a session capability: a DPAPI-sealed receipt
//! binds session, identifier, extension, size, digest, tool and servers, so Read never gains access to an outside path.
//!
//! In tool-results/<session>: `<uuid>.<ext>` holds the exact bytes, `<uuid>.receipt` its sealed binding, and
//! `<uuid>.pending` exists only while the pair is unfinished. Sizes and counts are not limited here.
use crate::{files, permissions::Decision, preview, vault, Session};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use uuid::Uuid;
#[allow(unsafe_code)]
mod held;
mod scan;
use held::{Folder, Part};
use scan::{active, pump, Scan};
#[cfg(test)]
mod tests;

const PREFIX: &str = "mcp-result:";
/// Follows a token to continue text at an exact byte: `mcp-result:<uuid>#byte=<offset>`.
const BYTE: &str = "#byte=";
const MAGIC: &str = "reframe-mcp-result-2";
const PENDING: &str = "reframe-mcp-pending-2";
const MAX_SEAL: usize = 64 * 1024;
const MAX_NAME: usize = 512;
/// The image Read limit. Larger images stay available as the saved file.
const MAX_IMAGE: u64 = 2 * 1024 * 1024;
/// One page of text: raw bytes, and its size as a JSON string, which leaves room in a 64 KiB hook payload.
const PAGE: u64 = 48 * 1024;
const PAGE_JSON: usize = 52_000;
const READ: &str = "ReadMcpResourceTool";
/// Resource helpers whose large output is saved. Template lists are refused instead, never saved.
const HELPERS: [&str; 2] = [READ, "ListMcpResourcesTool"];
const INVALID: &str = "Saved resource receipt is not valid";
const MISSING: &str = "No such saved resource in this session";

#[derive(Debug)]
pub(crate) struct SavedResource {
    /// The user's file, holding the exact bytes.
    pub(crate) path: PathBuf,
    /// Accepted as Read's file_path in the session that saved it.
    pub(crate) token: String,
    /// Size of the saved file.
    pub(crate) bytes: u64,
}

const TYPES: [(&str, &str); 23] = [
    ("application/pdf", "pdf"),
    ("application/json", "json"),
    ("text/csv", "csv"),
    ("text/plain", "txt"),
    ("text/html", "html"),
    ("text/markdown", "md"),
    ("application/zip", "zip"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/msword", "doc"),
    ("application/vnd.ms-excel", "xls"),
    ("audio/mpeg", "mp3"),
    ("audio/wav", "wav"),
    ("audio/ogg", "ogg"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/svg+xml", "svg"),
    ("application/octet-stream", "bin"),
];

/// Server text only selects from the table, it never reaches a file name.
fn extension(mime: Option<&str>) -> &'static str {
    let mime = mime.unwrap_or_default().split(';').next().unwrap_or_default().trim();
    TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(mime))
        .map_or("bin", |(_, ext)| *ext)
}

fn folder(session: &Session, create: bool) -> Result<Folder, String> {
    let root = session.transcript.parent().ok_or("Missing session storage")?;
    let raw = root.to_str().ok_or("Session storage path is not Unicode")?;
    // A verbatim prefix would make the reported path unusable in many Windows programs.
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    if !raw.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !raw.get(1..3).is_some_and(|s| matches!(s, ":/" | ":\\"))
    {
        return Err("Saved resources require a local drive path".into());
    }
    Folder::open(
        Path::new(raw),
        &["tool-results", &session.history.id.to_string()],
        create,
    )
}

fn entry_path(dir: &Path, id: Uuid, ext: &str) -> PathBuf {
    dir.join(format!("{id}.{ext}"))
}

/// What a receipt binds besides session, identifier and content.
struct Binding {
    ext: &'static str,
    /// Complete tool output rather than one resource. It is always text.
    output: bool,
    /// The tool whose permission also governs reading the result back.
    helper: String,
    servers: Vec<String>,
}

impl Binding {
    fn new(ext: &'static str, output: bool, helper: &str, servers: &[impl AsRef<str>]) -> Result<Self, String> {
        let mut servers: Vec<_> = servers.iter().map(|s| s.as_ref().to_owned()).collect();
        servers.sort();
        servers.dedup();
        if servers.is_empty() || servers.iter().any(|s| s.is_empty() || s.len() > MAX_NAME) {
            return Err("Invalid resource server name".into());
        }
        // An ordinary tool belongs to exactly one server.
        let own_tool = || {
            let tool = helper.strip_prefix("mcp__")?.strip_prefix(servers[0].as_str())?;
            let tool = tool.strip_prefix("__")?;
            let plain = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
            (servers.len() == 1 && !tool.is_empty() && tool.bytes().all(plain)).then_some(())
        };
        if helper.len() > MAX_NAME || !HELPERS.contains(&helper) && own_tool().is_none() {
            return Err("Results of this tool cannot be saved".into());
        }
        Ok(Self {
            ext,
            output,
            helper: helper.into(),
            servers,
        })
    }

    /// The servers come last, as JSON on one line, so no name can be read as another field.
    fn receipt(&self, session: Uuid, id: Uuid, scan: &Scan) -> String {
        format!(
            "{MAGIC}\n{session}\n{id}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.ext,
            if self.output { "output" } else { "content" },
            self.helper,
            scan.size,
            scan.digest,
            json!(self.servers)
        )
    }

    /// The binding claimed by a receipt of this session and identifier. The content is not checked yet.
    fn parse(text: &str, session: Uuid, id: Uuid) -> Option<Self> {
        let rest = text.strip_prefix(&format!("{MAGIC}\n{session}\n{id}\n"))?;
        let fields: Vec<_> = rest.splitn(6, '\n').collect();
        let [ext, kind, helper, _, _, servers] = fields[..] else {
            return None;
        };
        let servers: Vec<String> = serde_json::from_str(servers).ok()?;
        Self::new(known(ext)?, kind == "output", helper, &servers).ok()
    }

    /// A denial of the tool or of any contributing server closes the whole result.
    fn allowed(&self, session: &Session) -> bool {
        if HELPERS.contains(&self.helper.as_str()) {
            return self
                .servers
                .iter()
                .all(|server| session.policy.resource_server_allowed(server, &self.helper));
        }
        session.policy.decide(&self.helper, &json!({})) != Decision::Deny
    }
}

fn known(ext: &str) -> Option<&'static str> {
    TYPES.iter().find(|(_, known)| *known == ext).map(|(_, ext)| *ext)
}

/// Sealed before the first content byte, so a later cleanup can prove which files an interrupted save owned.
fn marker(session: Uuid, id: Uuid, ext: &str) -> String {
    format!("{PENDING}\n{session}\n{id}\n{ext}")
}

fn seal(text: String) -> Result<Vec<u8>, String> {
    let sealed =
        vault::crypt(&mut text.into_bytes(), true).map_err(|_| "Windows could not protect the resource receipt")?;
    if sealed.len() > MAX_SEAL {
        return Err("Too many servers contributed to this result".into());
    }
    Ok(sealed)
}

/// All names are taken exclusively before content is written. Removing the marker commits the pair. Any earlier
/// error or cancellation deletes exactly the files created here; after a crash `recover` does it.
fn publish(
    folder: &Folder,
    session: Uuid,
    id: Uuid,
    binding: &Binding,
    mut source: impl Read,
    cancel: &AtomicBool,
) -> Result<(PathBuf, u64), String> {
    active(cancel)?;
    let path = entry_path(&folder.path, id, binding.ext);
    let sealed = seal(marker(session, id, binding.ext))?;
    // Declared first, dropped last: the marker outlives the files it accounts for.
    let mut pending = Part::create(&entry_path(&folder.path, id, "pending"))?;
    folder.check()?;
    pending.write(&sealed)?;
    pending.sync()?;
    let mut receipt = Part::create(&entry_path(&folder.path, id, "receipt"))?;
    let mut raw = Part::create(&path)?;
    let scan = pump(&mut source, cancel, |chunk| raw.write(chunk))?;
    if binding.output && !scan.utf8 {
        return Err("Tool output is not UTF-8 text".into());
    }
    raw.sync()?;
    receipt.write(&seal(binding.receipt(session, id, &scan))?)?;
    receipt.sync()?;
    active(cancel)?;
    pending.discard()?;
    receipt.keep();
    raw.keep();
    Ok((path, scan.size))
}

fn store(session: &Session, source: impl Read, binding: &Binding) -> Result<SavedResource, String> {
    let folder = folder(session, true)?;
    let id = Uuid::new_v4();
    let (path, bytes) = publish(&folder, session.history.id, id, binding, source, &session.cancel)?;
    Ok(SavedResource {
        path,
        token: format!("{PREFIX}{id}"),
        bytes,
    })
}

/// Saves validated, decoded content of a resource read directly or embedded in a prompt. `server` is the
/// trusted connection name, not a label from the reply.
pub(crate) fn save_stream(
    session: &Session,
    source: impl Read,
    mime: Option<&str>,
    server: &str,
) -> Result<SavedResource, String> {
    store(session, source, &Binding::new(extension(mime), false, READ, &[server])?)
}

/// Saves content embedded in the reply of an ordinary tool. Reading it back stays subject to the permission of
/// `qualified_tool`, the exact `mcp__<server>__<tool>` that produced it.
pub(crate) fn save_embedded_stream(
    session: &Session,
    source: impl Read,
    mime: Option<&str>,
    server: &str,
    qualified_tool: &str,
) -> Result<SavedResource, String> {
    if HELPERS.contains(&qualified_tool) {
        return Err("Embedded content requires the tool that produced it".into());
    }
    let binding = Binding::new(extension(mime), false, qualified_tool, &[server])?;
    store(session, source, &binding)
}

/// Saves the complete serialized output of one call. `helper` is the exact tool name: ReadMcpResourceTool,
/// ListMcpResourcesTool or `mcp__<server>__<tool>`. `servers` are all connections whose data it contains.
pub(crate) fn save_text_stream(
    session: &Session,
    source: impl Read,
    helper: &str,
    servers: &[impl AsRef<str>],
) -> Result<SavedResource, String> {
    store(session, source, &Binding::new("txt", true, helper, servers)?)
}

/// Removes what interrupted saves of this session left behind and returns how many there were. Saves still
/// running, finished results, language server results and unknown files are not touched.
pub(crate) fn recover(session: &Session) -> Result<usize, String> {
    let root = session.transcript.parent().ok_or("Missing session storage")?;
    let results = root.join("tool-results").join(session.history.id.to_string());
    if fs::symlink_metadata(results).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return Ok(0);
    }
    let folder = folder(session, false)?;
    let ids: Vec<Uuid> = fs::read_dir(&folder.path)
        .map_err(|_| "Cannot inspect session result directory")?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            canonical(name.to_str()?.strip_suffix(".pending")?)
        })
        .collect();
    let removed = ids
        .into_iter()
        .filter(|id| reclaim(&folder, session.history.id, *id).is_some());
    Ok(removed.count())
}

fn reclaim(folder: &Folder, session: Uuid, id: Uuid) -> Option<()> {
    // Exclusive, so this fails while the save that created it is running.
    let mut pending = Part::reopen(&entry_path(&folder.path, id, "pending")).ok()?;
    let plain = vault::crypt(&mut pending.read(MAX_SEAL)?, false).ok()?;
    let ext = known(std::str::from_utf8(&plain).ok()?.rsplit('\n').next()?)?;
    if marker(session, id, ext).as_bytes() != plain {
        return None;
    }
    let mut parts = Vec::new();
    for ext in [ext, "receipt"] {
        match Part::reopen(&entry_path(&folder.path, id, ext)) {
            Ok(part) => parts.push(part),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    for part in parts {
        part.discard().ok()?;
    }
    pending.discard().ok()
}

fn canonical(text: &str) -> Option<Uuid> {
    Uuid::parse_str(text).ok().filter(|id| id.to_string() == text)
}

/// A checked result. The handles keep file and directories in place, so what was verified is what gets read.
struct Verified {
    file: File,
    scan: Scan,
    binding: Binding,
    path: PathBuf,
    id: Uuid,
    folder: Folder,
}

fn verified(session: &Session, id: &str) -> Result<Verified, String> {
    let id = canonical(id).ok_or("Invalid saved resource identifier")?;
    let folder = folder(session, false).map_err(|_| MISSING)?;
    let mut sealed = Vec::new();
    held::content(&entry_path(&folder.path, id, "receipt"))
        .ok_or(MISSING)?
        .take(MAX_SEAL as u64 + 1)
        .read_to_end(&mut sealed)
        .map_err(|_| MISSING)?;
    if sealed.len() > MAX_SEAL {
        return Err(INVALID.into());
    }
    let plain = vault::crypt(&mut sealed, false).map_err(|_| INVALID)?;
    let text = std::str::from_utf8(&plain).map_err(|_| INVALID)?;
    let binding = Binding::parse(text, session.history.id, id)
        .ok_or("The saved resource receipt is not valid or belongs to another session")?;
    // A denial added after saving, also before a resume, closes earlier results.
    if !binding.allowed(session) {
        return Err("Reading results of this tool or server is denied".into());
    }
    let path = entry_path(&folder.path, id, binding.ext);
    let mut file = held::content(&path).ok_or("The saved resource file is missing, redirected or in use")?;
    // A crash before the commit can leave a complete pair beside its marker. Checked with the content held, so
    // neither a commit nor a cleanup can be under way. Anything but proven absence refuses the result.
    match fs::symlink_metadata(entry_path(&folder.path, id, "pending")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err("Saving this resource was not completed".into()),
    }
    let scan = pump(&mut file, &session.cancel, |_| Ok(()))?;
    if binding.receipt(session.history.id, id, &scan) != text {
        return Err("The saved resource was changed".into());
    }
    Ok(Verified {
        file,
        scan,
        binding,
        path,
        id,
        folder,
    })
}

/// Longest prefix that fits one page once serialized as a JSON string.
fn page_prefix(text: &str) -> &str {
    let mut cost = 0;
    for (index, c) in text.char_indices() {
        cost += match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
            '\0'..='\x1f' => 6,
            _ => c.len_utf8(),
        };
        if cost > PAGE_JSON {
            return &text[..index];
        }
    }
    text
}

impl Verified {
    /// One status line, then exact text. Joining the pages without their status lines gives the saved bytes.
    fn page(&mut self, start: u64) -> Result<Value, String> {
        const FAILED: &str = "Cannot read the saved resource";
        let total = self.scan.size;
        if start > total {
            return Err(format!("Byte offset {start} is past the end ({total} bytes)"));
        }
        let mut bytes = Vec::new();
        self.file.seek(SeekFrom::Start(start)).map_err(|_| FAILED)?;
        (&mut self.file)
            .take(PAGE)
            .read_to_end(&mut bytes)
            .map_err(|_| FAILED)?;
        // The whole file is valid UTF-8, so an error is a character cut by the start or the end of this page.
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(e) if e.error_len().is_none() => std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| FAILED)?,
            Err(_) => {
                return Err(format!(
                    "Byte offset {start} is inside a character; use the offset from the previous page"
                ))
            }
        };
        let text = page_prefix(text);
        let end = start + text.len() as u64;
        let next = if end < total {
            format!("continue with Read file_path={PREFIX}{}{BYTE}{end}", self.id)
        } else {
            "end of content".into()
        };
        Ok(Value::String(format!(
            "[Saved text, bytes {start}-{end} of {total}; {next}. Exact text follows this line.]\n{text}"
        )))
    }

    fn describe(&self) -> Value {
        Value::String(format!(
            "Content ({}, {} bytes) is saved at {}. Read cannot display this format or size; nothing was opened or run.",
            self.binding.ext,
            self.scan.size,
            self.path.display()
        ))
    }

    fn show(&mut self, session: &Session, input: &Value, start: Option<u64>) -> Result<Value, String> {
        let ranged = ["offset", "limit", "pages"]
            .iter()
            .any(|key| input.get(key).is_some_and(|value| !value.is_null()));
        if let Some(start) = start {
            if ranged {
                return Err("Omit offset, limit and pages when file_path contains a byte offset".into());
            }
            if !self.scan.utf8 {
                return Err("Byte offsets apply only to text".into());
            }
            return self.page(start);
        }
        // Line display drops exact line endings, so complete output uses it only for an explicit range.
        if self.binding.output && !ranged {
            return self.page(0);
        }
        let ext = self.binding.ext;
        let budget = match ext {
            "png" | "jpg" | "gif" | "webp" => Some(MAX_IMAGE),
            _ => preview::core(ext).map(|_| preview::MAX_INPUT as u64),
        };
        if budget.is_some_and(|max| self.scan.size > max)
            || budget.is_none() && !self.binding.output && (self.scan.nul || !self.scan.utf8)
        {
            return Ok(self.describe());
        }
        let mut input = input.clone();
        input["file_path"] = json!(format!("{}.{ext}", self.id));
        // Fresh state: neither read snapshots nor the unchanged-file shortcut of the session are involved.
        let mut reader = files::Files::default();
        let at = files::At::root(&self.folder.path);
        if let Some(blocks) = reader.media(at, &input, &session.cancel)? {
            return Ok(blocks);
        }
        let lines = reader.run_cancellable(at, "Read", &input, &session.cancel);
        active(&session.cancel)?;
        match lines {
            Ok(text) if page_prefix(&text).len() == text.len() => Ok(Value::String(text)),
            // Too large for the line reader, or a line too long for one page.
            _ if !ranged => self.page(0),
            Ok(_) => Err("These lines exceed one page; use a smaller limit".into()),
            Err(error) => Err(format!(
                "{error}. For exact text by byte offset use file_path={PREFIX}{}{BYTE}0",
                self.id
            )),
        }
    }
}

/// None only when file_path is not a saved resource token. The caller authorizes the Read first; this adds the
/// current denials for the tool and servers the content came from. `eligible` says whether the caller could use the
/// tool with this exact name itself, which its receipt proves to have produced the content.
pub(crate) fn read_for(
    session: &Session,
    input: &Value,
    eligible: impl Fn(&str) -> bool,
) -> Option<Result<Value, String>> {
    let token = input["file_path"].as_str()?.strip_prefix(PREFIX)?;
    Some(open(session, input, token, eligible))
}

/// For a caller that may use every tool.
#[cfg(test)]
pub(crate) fn read(session: &Session, input: &Value) -> Option<Result<Value, String>> {
    read_for(session, input, |_| true)
}

fn open(session: &Session, input: &Value, token: &str, eligible: impl Fn(&str) -> bool) -> Result<Value, String> {
    let (id, start) = match token.split_once(BYTE) {
        None => (token, None),
        Some((id, text)) => {
            let start = text.parse::<u64>().ok().filter(|n| n.to_string() == text);
            (id, Some(start.ok_or("Invalid byte offset")?))
        }
    };
    let mut saved = verified(session, id)?;
    if !eligible(&saved.binding.helper) {
        return Err("The tool that saved this result is not available here, so the result cannot be read".into());
    }
    let shown = saved.show(session, input, start);
    active(&session.cancel)?;
    shown.map_err(|error| format!("{error} (saved resource: {})", saved.path.display()))
}
