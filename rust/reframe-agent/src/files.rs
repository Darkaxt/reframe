// Tool contracts adapted from https://github.com/Twigpine/openclaude at 2fb88b8f9820f2cb2a3fc3389091feb118ca4e78.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use globset::{GlobBuilder, GlobMatcher};
use regex::RegexBuilder;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_FILE: usize = 1024 * 1024;
const MAX_IMAGE: usize = 2 * MAX_FILE;
const MAX_SCAN_BYTES: usize = 16 * MAX_FILE;
const MAX_OUTPUT: usize = 64 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 32;
const MAX_ROWS: usize = 2_000;
const UNCHANGED: &str = "File unchanged since last read. The content from the earlier Read tool_result in this conversation is still current — refer to that instead of re-reading.";

// tweakcc-fixed read-default-lines; only the implicit text range changes.
fn read_default(setting: Option<&str>) -> usize {
    setting
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_ROWS)
        .min(MAX_ROWS)
}
fn default_lines() -> usize {
    read_default(std::env::var("CLAUDE_CODE_READ_DEFAULT_LINES").ok().as_deref())
}
const TRUNCATED: &str = "[Results truncated or scan limit reached]";

pub fn schemas(codex: bool) -> Vec<Value> {
    let string = json!({"type":"string"});
    let uint = json!({"type":"integer","minimum":0});
    let boolean = json!({"type":"boolean"});
    let tool = |name: &str, description: &str, mut properties: Value, required: Value| {
        // Responses strict mode requires every property. Null preserves omitted defaults.
        if codex {
            for (key, spec) in properties.as_object_mut().unwrap() {
                if !required.as_array().unwrap().iter().any(|v| v == key) {
                    spec["type"] = json!([spec["type"], "null"]);
                    if let Some(values) = spec.get_mut("enum").and_then(Value::as_array_mut) {
                        values.push(Value::Null);
                    }
                }
            }
        }
        json!({
            "name": name, "description": description,
            "input_schema": {
                "type":"object", "properties":properties, "required":required,
                "additionalProperties":false
            }
        })
    };
    vec![
        tool(
            "Read",
            &format!("Read workspace text with line numbers, PNG/JPEG/WebP/GIF images, or Jupyter notebook cells with stored outputs (never executed). For text, offset is the starting line (1-based; 0 means 1) and limit is a line count (default {}). Notebook offset is a zero-based cell index and limit is a cell count. For PDF use pages (1-based, e.g. 3 or 2-5, max 20; required above 10 pages). Word, spreadsheets, PPTX, PSD/PSB, SVG/SVGZ, PDF-compatible AI, FIG and native Craft documents return located text and a first view. Use pages for specific visual views in document order instead. No offset/limit for these formats or images.", default_lines()),
            json!({
                "file_path":string,"pages":string,"offset":uint,"limit":{"type":"integer","minimum":1,"maximum":MAX_ROWS}
            }),
            json!(["file_path"]),
        ),
        tool(
            "Write",
            "Atomically write UTF-8 text within the workspace. Overwriting requires a successful Read of the current content.",
            json!({"file_path":string,"content":string}),
            json!(["file_path", "content"]),
        ),
        tool(
            "Edit",
            "Atomically replace exact text after a successful Read of the current content; old_string must be unique unless replace_all is true.",
            json!({"file_path":string,"old_string":string,"new_string":string,"replace_all":boolean}),
            json!(["file_path", "old_string", "new_string"]),
        ),
        tool(
            "NotebookEdit",
            "Replace, insert, or delete a cell in a previously read Jupyter notebook. Use its absolute workspace path and an actual cell ID or zero-based cell-N. Insert after the specified cell, or at the beginning with no ID; insertion requires a cell type.",
            json!({
                "notebook_path":string,"cell_id":string,"new_source":string,
                "cell_type":{"type":"string","enum":["code","markdown"]},
                "edit_mode":{"type":"string","enum":["replace","insert","delete"],"default":"replace"}
            }),
            json!(["notebook_path", "new_source"]),
        ),
        tool(
            "Grep",
            "Search workspace UTF-8 files with Rust regex. Default files_with_matches; content supports line numbers (default on), context (-C or context overrides -A/-B), multiline enables dotall. Filter by type (e.g. rust, py, ts) or glob. Default 250 rows, offset skips rows. Hidden paths skipped; scan and output bounded.",
            json!({
                "pattern":string,"path":string,"glob":string,"-i":boolean,"-n":boolean,"head_limit":uint,"offset":uint,
                "-A":uint,"-B":uint,"-C":uint,"context":uint,"multiline":boolean,"type":string,
                "output_mode":{"type":"string","enum":["files_with_matches","content","count"]}
            }),
            json!(["pattern"]),
        ),
        tool(
            "Glob",
            "Find workspace files matching a glob, newest first within a bounded scan; skips hidden paths.",
            json!({"pattern":string,"path":string}),
            json!(["pattern"]),
        ),
    ]
}

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key].as_str().ok_or_else(|| format!("Expected string: {key}"))
}

fn number(input: &Value, key: &str, default: usize) -> Result<usize, String> {
    match input.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("Expected nonnegative integer: {key}")),
    }
}

fn flag(input: &Value, key: &str, default: bool) -> Result<bool, String> {
    input.get(key).map_or(Ok(default), |v| {
        v.as_bool().ok_or_else(|| format!("Expected boolean: {key}"))
    })
}

fn reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn normal_component(name: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        let name = name.to_string_lossy();
        let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ["COM", "LPT"].iter().any(|prefix| {
                stem.strip_prefix(prefix).is_some_and(|n| {
                    matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            });
        !reserved && !name.ends_with(['.', ' ']) && !name.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c))
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        true
    }
}

fn io_error(error: io::Error) -> String {
    error.to_string()
}

struct Workspace<'a> {
    supplied: &'a Path,
    canonical: PathBuf,
}

impl<'a> Workspace<'a> {
    fn new(root: &'a Path) -> Result<Self, String> {
        let canonical = fs::canonicalize(root).map_err(io_error)?;
        if !canonical.is_dir() {
            return Err("Workspace root is not a directory".into());
        }
        Ok(Self {
            supplied: root,
            canonical,
        })
    }

    fn resolve(&self, raw: &Path, missing_leaf: bool) -> Result<PathBuf, String> {
        let relative = if raw.is_absolute() {
            raw.strip_prefix(&self.canonical)
                .or_else(|_| raw.strip_prefix(self.supplied))
                .map_err(|_| "Absolute path is outside workspace".to_string())?
        } else {
            raw
        };
        let mut path = self.canonical.clone();
        let mut parts = relative.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::CurDir => continue,
                Component::Normal(name) if normal_component(name) => path.push(name),
                _ => return Err("Unsupported path component".into()),
            }
            match fs::symlink_metadata(&path) {
                Ok(meta) if reparse(&meta) => return Err("Workspace links and reparse points are not followed".into()),
                Ok(_) => {}
                Err(e) if missing_leaf && parts.peek().is_none() && e.kind() == io::ErrorKind::NotFound => {
                    return Ok(path)
                }
                Err(e) => return Err(io_error(e)),
            }
        }
        let result = fs::canonicalize(path).map_err(io_error)?;
        if !result.starts_with(&self.canonical) {
            return Err("Path resolved outside workspace".into());
        }
        Ok(result)
    }
}

fn bytes(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(io_error)?;
    if reparse(&meta) || !meta.is_file() || meta.len() > max as u64 {
        return Err("Expected a regular file within the byte limit".into());
    }
    let mut result = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take((max + 1) as u64)
        .read_to_end(&mut result)
        .map_err(io_error)?;
    if result.len() > max {
        return Err("File exceeded the byte limit while reading".into());
    }
    Ok(result)
}

fn utf8(data: &[u8]) -> Result<&str, String> {
    if data.contains(&0) {
        return Err("Binary files are not supported".into());
    }
    std::str::from_utf8(data).map_err(|_| "File is not UTF-8".into())
}

/// Read project guidance verbatim under the workspace and file byte limits.
/// Unlike tool Read, this neither formats/paginates text nor authorizes mutations.
pub fn read_raw_text(root: &Path, path: &Path) -> Result<String, String> {
    let path = Workspace::new(root)?.resolve(path, false)?;
    let data = bytes(&path, MAX_FILE)?;
    Ok(utf8(&data)?.to_owned())
}

fn numbered_text(content: &str, start: usize, limit: usize) -> Result<(String, bool), String> {
    use std::fmt::Write as _;

    // Reserve room for the range and continuation metadata, even on a full page.
    const FOOTER_BUDGET: usize = 256;
    if content.is_empty() {
        return Ok((
            "<system-reminder>Warning: the file exists but the contents are empty.</system-reminder>".into(),
            false,
        ));
    }
    let total = content.lines().count();
    if start > total {
        return Ok((format!("<system-reminder>Warning: the file exists but is shorter than the provided offset ({start}). The file has {total} lines.</system-reminder>"), false));
    }

    let mut rendered = String::new();
    let mut next = start;
    let mut capped = false;
    for line in content.lines().skip(start - 1).take(limit) {
        let prefix = format!("{next:>6}→");
        if rendered.len() + prefix.len() + line.len() + 1 > MAX_OUTPUT - FOOTER_BUDGET {
            if next == start {
                return Err(format!(
                    "Line {start} exceeds the Read output byte limit ({total} total lines). To skip it, use offset {}.",
                    start + 1
                ));
            }
            capped = true;
            break;
        }
        if next != start {
            rendered.push('\n');
        }
        rendered.push_str(&prefix);
        rendered.push_str(line);
        next += 1;
    }
    if next <= total {
        let status = if capped {
            "Read output byte limit reached"
        } else {
            "Read line limit reached"
        };
        let _ = write!(
            rendered,
            "\n[{status}: showing lines {start}–{} of {total}; next offset: {next}]",
            next - 1
        );
    }
    Ok((rendered, !capped))
}

fn active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn replace(
    workspace: &Workspace<'_>,
    path: &Path,
    content: &str,
    original: Option<&[u8]>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    if content.len() > MAX_FILE {
        return Err("Content exceeds the byte limit".into());
    }
    utf8(content.as_bytes())?;
    let existing = match fs::symlink_metadata(path) {
        Ok(meta) if original.is_some() && meta.is_file() && !reparse(&meta) => Some(meta),
        Ok(_) if original.is_none() => return Err("Target appeared before creation; Read it before overwriting".into()),
        Ok(_) => return Err("Target is not a regular file".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && original.is_none() => None,
        Err(e) => return Err(io_error(e)),
    };
    let parent = path.parent().ok_or("Missing target directory")?;
    workspace.resolve(parent, false)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    temp.write_all(content.as_bytes()).map_err(io_error)?;
    if let Some(meta) = &existing {
        temp.as_file().set_permissions(meta.permissions()).map_err(io_error)?;
    }
    temp.as_file().sync_all().map_err(io_error)?;
    if let Some(previous) = original {
        workspace.resolve(path, false)?;
        if bytes(path, MAX_FILE)? != previous {
            return Err("File changed during replacement; Read it again".into());
        }
        active(cancel)?;
        temp.persist(path)
    } else {
        workspace.resolve(parent, false)?;
        active(cancel)?;
        temp.persist_noclobber(path)
    }
    .map_err(|e| io_error(e.error))?;
    Ok(format!("Wrote {} bytes", content.len()))
}

#[derive(Default)]
struct Output {
    text: String,
    truncated: bool,
}
impl Output {
    fn line(&mut self, line: &str) -> bool {
        if self.text.len() + line.len() + 1 > MAX_OUTPUT - TRUNCATED.len() {
            self.truncated = true;
            return false;
        }
        self.text.push_str(line);
        self.text.push('\n');
        true
    }
    fn finish(mut self) -> String {
        if self.truncated {
            self.text.push_str(TRUNCATED);
        }
        self.text
    }
}

// OpenClaude src/utils/notebook.ts: keep source line breaks and read persisted outputs only.
fn notebook_string(value: &Value, separator: &str) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Array(parts) => {
            let mut s = String::new();
            for (i, part) in parts.iter().enumerate() {
                if i != 0 {
                    s.push_str(separator);
                }
                s.push_str(part.as_str().ok_or("Expected a notebook string")?);
            }
            Ok(s)
        }
        _ => Err("Expected notebook text or an array of strings".into()),
    }
}

fn cell_outputs(cell: &Value, image_available: bool) -> Result<(String, Option<Value>), String> {
    let mut rendered = String::new();
    let mut image = None;
    let mut size = 0;
    for out in cell["outputs"].as_array().into_iter().flatten() {
        let data = &out["data"];
        let kind = out["output_type"].as_str().unwrap_or_default();
        let text = match kind {
            "stream" => notebook_string(&out["text"], "")?,
            "execute_result" | "display_data" => data
                .get("text/plain")
                .map(|v| notebook_string(v, ""))
                .transpose()?
                .unwrap_or_default(),
            "error" => format!(
                "{}: {}\n{}",
                text(out, "ename")?,
                text(out, "evalue")?,
                notebook_string(&out["traceback"], "\n")?
            ),
            _ => continue,
        };
        let picture = matches!(kind, "execute_result" | "display_data")
            .then(|| {
                ["image/png", "image/jpeg"].into_iter().find_map(|mime| {
                    data[mime]
                        .as_str()
                        .map(|s| (mime, s.chars().filter(|c| !c.is_whitespace()).collect::<String>()))
                })
            })
            .flatten();
        size += text.encode_utf16().count() + picture.as_ref().map_or(0, |(_, s)| s.len());
        if size > 10_000 {
            return Ok(("\n[Outputs are too large to include]".into(), None));
        }
        if !text.is_empty() {
            rendered.push_str("\n\n");
            rendered.push_str(&text);
        }
        if let Some((mime, encoded)) = picture {
            let valid = STANDARD.decode(&encoded).is_ok_and(|bytes| match mime {
                "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                _ => bytes.starts_with(b"\xff\xd8\xff"),
            });
            if !valid {
                rendered.push_str("\n[Invalid notebook image omitted]");
            } else if image_available && image.is_none() {
                image = Some(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":encoded}}));
                rendered.push_str("\n[Notebook image output]");
            } else {
                rendered.push_str("\n[Additional notebook image omitted]");
            }
        }
    }
    Ok((rendered, image))
}

fn notebook_blocks(data: &[u8], offset: usize, limit: usize) -> Result<Value, String> {
    let notebook: Value = serde_json::from_slice(data).map_err(|e| format!("Invalid notebook JSON: {e}"))?;
    if notebook["nbformat"].as_u64() != Some(4) {
        return Err("Expected a Jupyter nbformat 4 notebook".into());
    }
    let cells = notebook["cells"].as_array().ok_or("Expected a notebook cells array")?;
    if offset >= cells.len() && (offset != 0 || !cells.is_empty()) {
        return Err("Notebook offset is beyond the last cell".into());
    }
    let language = notebook["metadata"]["language_info"]["name"]
        .as_str()
        .unwrap_or("python");
    let mut image = None;
    let mut output = Output::default();
    for (i, cell) in cells.iter().enumerate().skip(offset) {
        if i - offset == limit {
            output.truncated = true;
            break;
        }
        let kind = match cell["cell_type"].as_str() {
            Some(kind @ ("code" | "markdown" | "raw")) => kind,
            _ => return Err(format!("Invalid notebook cell type at cell {}", i + 1)),
        };
        let source = notebook_string(&cell["source"], "")?;
        let id = cell["id"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("cell-{i}"));
        let metadata = if kind != "code" {
            format!("<cell_type>{kind}</cell_type>")
        } else if language != "python" {
            format!("<language>{language}</language>")
        } else {
            String::new()
        };
        let (outputs, picture) = if kind == "code" {
            cell_outputs(cell, image.is_none())?
        } else {
            (String::new(), None)
        };
        let tag = format!("cell id={}", json!(id));
        if !output.line(&format!("<{tag}>{metadata}{source}</{tag}>{outputs}")) {
            if i == offset {
                return Err(format!("Notebook cell {i} exceeds the Read output byte limit"));
            }
            break;
        }
        if picture.is_some() {
            image = picture;
        }
    }
    if cells.is_empty() {
        output.line("[Empty notebook]");
    }
    let mut blocks = vec![json!({"type":"text","text":output.finish()})];
    blocks.extend(image);
    Ok(Value::Array(blocks))
}

// Notebook reads record the exact bytes rendered, not a second read of the path.
fn read_media(
    root: &Path,
    input: &Value,
    notebook_reads: &mut ReadSnapshots,
    cancel: &AtomicBool,
) -> Result<Option<Value>, String> {
    let raw = Path::new(text(input, "file_path")?);
    let ext = raw
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let preview = crate::preview::core(&ext).is_some();
    if !preview && input.get("pages").is_some() {
        return Err("pages requires a PDF or supported preview document".into());
    }
    let media_type = match ext.as_str() {
        _ if preview => "",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ipynb" => "",
        _ => return Ok(None),
    };
    let canonical = fs::canonicalize(root).map_err(io_error)?;
    if !canonical.is_dir() {
        return Err("Workspace root is not a directory".into());
    }
    let path = Workspace {
        supplied: root,
        canonical,
    }
    .resolve(raw, false)?;
    if preview {
        if input.get("offset").is_some() || input.get("limit").is_some() {
            return Err("Use pages instead of offset/limit for preview documents".into());
        }
        let pages = match input.get("pages") {
            None => "",
            Some(v) => v
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 32 && !s.contains('\0'))
                .ok_or("Expected pages like 3 or 1-5")?,
        };
        let data = bytes(&path, crate::preview::MAX_INPUT)
            .map_err(|e| format!("{e}; preview input limit 64 MiB, split larger files first"))?;
        return crate::process::preview(data, &ext, pages, cancel).map(Some);
    }
    if ext == "ipynb" {
        let offset = number(input, "offset", 0)?;
        let limit = number(input, "limit", MAX_ROWS)?;
        if !(1..=MAX_ROWS).contains(&limit) {
            return Err("Invalid Read limit".into());
        }
        let data = bytes(&path, MAX_FILE)?;
        let notebook = notebook_blocks(&data, offset, limit)?;
        remember_read(notebook_reads, path, &data);
        return Ok(Some(notebook));
    }
    if input.get("offset").is_some() || input.get("limit").is_some() {
        return Err("Image Read does not accept offset or limit".into());
    }
    let data = bytes(&path, MAX_IMAGE)?;
    if image_type(&data) != Some(media_type) {
        return Err(format!("File does not have the expected {media_type} signature"));
    }
    Ok(Some(json!([{"type": "image", "source": {
        "type": "base64", "media_type": media_type, "data": STANDARD.encode(data)
    }}])))
}

fn image_type(data: &[u8]) -> Option<&'static str> {
    match data {
        [137, 80, 78, 71, 13, 10, 26, 10, ..] => Some("image/png"),
        [255, 216, 255, ..] => Some("image/jpeg"),
        _ if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP".as_slice()) => Some("image/webp"),
        _ if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") => Some("image/gif"),
        _ => None,
    }
}

/// Explicit user input only. Never resolve paths supplied in prompt text or by the host.
#[derive(Default)]
pub struct Attachments {
    pub(crate) blocks: Vec<Value>,
    size: usize,
}
impl Attachments {
    fn add(&mut self, data: &[u8]) -> Result<(), String> {
        let mime = image_type(data).ok_or("Expected a PNG, JPEG, GIF or WebP image")?;
        if self.size + data.len() > MAX_IMAGE || self.blocks.len() >= 20 {
            return Err("Attach at most 20 images totaling 2 MiB".into());
        }
        self.size += data.len();
        self.blocks
            .push(json!({"type":"image","source":{"type":"base64","media_type":mime,"data":STANDARD.encode(data)}}));
        Ok(())
    }
    pub fn from_encoded(values: &[Value]) -> Result<Self, String> {
        let mut images = Self::default();
        for value in values {
            let encoded = value
                .as_str()
                .filter(|s| s.len() <= MAX_IMAGE.div_ceil(3) * 4)
                .ok_or("Expected base64 image up to 2 MiB")?;
            images.add(&STANDARD.decode(encoded).map_err(|_| "Invalid base64 image")?)?;
        }
        Ok(images)
    }
    pub fn from_paths(root: &Path, paths: &[PathBuf]) -> Result<Self, String> {
        let mut images = Self::default();
        let workspace = Workspace {
            supplied: root,
            canonical: fs::canonicalize(root).map_err(io_error)?,
        };
        for path in paths {
            images.add(&bytes(&workspace.resolve(path, false)?, MAX_IMAGE - images.size)?)?;
        }
        Ok(images)
    }
    pub(crate) fn collect_read(&mut self, content: &mut Value) -> Result<(), String> {
        let Some(blocks) = content.as_array_mut() else {
            return Ok(());
        };
        let Some(start) = blocks.iter().position(|b| b["type"] == "image") else {
            return Ok(());
        };
        // Read produces canonical padded base64. Reserve the entire range or none of it.
        let count = blocks.len() - start;
        let total: usize = blocks[start..]
            .iter()
            .map(|b| {
                let s = b["source"]["data"].as_str().unwrap_or_default();
                s.len() / 4 * 3 - (s.len() - s.trim_end_matches('=').len())
            })
            .sum();
        if self.blocks.len() + count > 20 || self.size + total > MAX_IMAGE {
            return Err("Image batch limit (20 images, 2 MiB total); request this file separately".into());
        }
        self.size += total;
        let first = self.blocks.len() + 1;
        self.blocks.extend(blocks.drain(start..));
        let note = format!("Attached after tool results: {count} image(s) starting at #{first}");
        if blocks.is_empty() {
            *content = Value::String(note);
        } else {
            blocks.push(json!({"type":"text","text":note}));
        }
        Ok(())
    }
}

fn glob(pattern: &str) -> Result<GlobMatcher, String> {
    if pattern.is_empty() || pattern.len() > 1024 {
        return Err("Invalid glob length".into());
    }
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| e.to_string())
}

fn matches_glob(matcher: Option<&GlobMatcher>, relative: &Path) -> bool {
    matcher.is_none_or(|m| m.is_match(relative) || relative.file_name().is_some_and(|name| m.is_match(Path::new(name))))
}

#[derive(Default)]
struct Scan {
    repo: bool,
    entries: usize,
    partial: bool,
    files: Vec<(PathBuf, Metadata)>,
}
impl Scan {
    fn walk(
        &mut self,
        directory: &Path,
        depth: usize,
        base: &Path,
        matcher: Option<&GlobMatcher>,
        cancel: &AtomicBool,
    ) {
        if depth >= MAX_DEPTH {
            self.partial = true;
            return;
        }
        let Ok(entries) = fs::read_dir(directory) else {
            self.partial = true;
            return;
        };
        for entry in entries {
            if cancel.load(Ordering::Acquire) || self.entries == MAX_ENTRIES {
                self.partial = true;
                return;
            }
            self.entries += 1;
            let Ok(entry) = entry else {
                self.partial = true;
                continue;
            };
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') || !normal_component(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.partial = true;
                continue;
            };
            if reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                if self.repo
                    && (matches!(
                        name.to_str(),
                        Some("node_modules" | "dist" | "build" | "out" | "coverage" | "__pycache__" | "vendor")
                    ) || path.join(".git").exists())
                {
                    continue;
                }
                self.walk(&path, depth + 1, base, matcher, cancel);
            } else if meta.is_file() && matches_glob(matcher, path.strip_prefix(base).unwrap_or(&path)) {
                self.files.push((path, meta));
            }
        }
    }
}

pub(crate) fn repo_walk(root: &Path, cancel: &AtomicBool) -> Result<Vec<String>, String> {
    let mut scan = Scan {
        repo: true,
        ..Default::default()
    };
    scan.walk(root, 0, root, None, cancel);
    active(cancel)?;
    if scan.partial {
        return Err("Incomplete RepoMap walk: access, depth or entry limit".into());
    }
    let mut paths = Vec::new();
    for (p, _) in scan.files {
        let relative = p.strip_prefix(root).map_err(|_| "Invalid source path")?;
        paths.push(relative.to_str().ok_or("Non-Unicode source path")?.replace('\\', "/"));
    }
    paths.sort_unstable();
    Ok(paths)
}

// GrepTool splits whitespace and non-braced comma lists into ordered -g overrides.
fn grep_filters(input: &Value) -> Result<Vec<(bool, GlobMatcher)>, String> {
    let mut filters = Vec::new();
    if input.get("glob").is_some() {
        let raw = text(input, "glob")?;
        if raw.len() > 1024 {
            return Err("Invalid glob length".into());
        }
        for group in raw.split_whitespace() {
            for pat in group
                .split(|c| c == ',' && !group.contains('{'))
                .filter(|s| !s.is_empty())
            {
                filters.push((!pat.starts_with('!'), glob(pat.strip_prefix('!').unwrap_or(pat))?));
            }
        }
    }
    Ok(filters)
}

fn type_filter(kind: &str) -> Result<globset::GlobSet, String> {
    let mut set = globset::GlobSetBuilder::new();
    let mut found = false;
    for &(names, patterns) in crate::default_types::DEFAULT_TYPES {
        if kind == "all" || names.contains(&kind) {
            found = true;
            for pattern in patterns {
                set.add(globset::Glob::new(pattern).map_err(|e| e.to_string())?);
            }
        }
    }
    if !found {
        return Err(format!("Unknown file type: {kind}"));
    }
    set.build().map_err(|e| e.to_string())
}

// Track lines, not copies of their text. A multi-line match marks every line it touches.
fn matching_lines(
    content: &str,
    regex: &regex::Regex,
    multiline: bool,
    cancel: &AtomicBool,
) -> Result<Vec<bool>, String> {
    let mut hits = Vec::new();
    let mut spans = regex.find_iter(content).peekable();
    let mut end = 0;
    for line in content.split_inclusive('\n') {
        active(cancel)?;
        end += line.len();
        if !multiline {
            let line = line
                .strip_suffix('\n')
                .map_or(line, |s| s.strip_suffix('\r').unwrap_or(s));
            hits.push(regex.is_match(line));
            continue;
        }
        let mut hit = false;
        while let Some(m) = spans.peek() {
            if m.start() > end || (m.start() == end && line.ends_with('\n')) {
                break;
            }
            hit = true;
            if m.end() > end {
                break;
            }
            spans.next();
            active(cancel)?;
        }
        hits.push(hit);
    }
    Ok(hits)
}

fn search(workspace: &Workspace<'_>, name: &str, input: &Value, cancel: &AtomicBool) -> Result<String, String> {
    let path = workspace.resolve(
        Path::new(if input.get("path").is_some() {
            text(input, "path")?
        } else {
            "."
        }),
        false,
    )?;
    let pattern = text(input, "pattern")?;
    let matcher = (name == "Glob").then(|| glob(pattern)).transpose()?;
    let mut scan = Scan::default();
    let meta = fs::symlink_metadata(&path).map_err(io_error)?;
    if !reparse(&meta) && meta.is_dir() {
        scan.walk(&path, 0, &path, matcher.as_ref(), cancel);
        active(cancel)?;
    } else if name == "Grep" && !reparse(&meta) && meta.is_file() {
        scan.files.push((path.clone(), meta));
    } else {
        return Err("Expected a search directory (or a regular file for Grep)".into());
    }
    let mut output = Output {
        truncated: scan.partial,
        ..Output::default()
    };
    if name == "Glob" {
        scan.files
            .sort_by(|(a, am), (b, bm)| bm.modified().ok().cmp(&am.modified().ok()).then_with(|| a.cmp(b)));
        for (i, (path, _)) in scan.files.iter().enumerate() {
            active(cancel)?;
            if i == MAX_ROWS {
                output.truncated = true;
                break;
            }
            if !output.line(
                &path
                    .strip_prefix(&workspace.canonical)
                    .unwrap_or(path)
                    .display()
                    .to_string(),
            ) {
                break;
            }
        }
        return Ok(output.finish());
    }
    if pattern.len() > 4096 {
        return Err("Regex exceeds the pattern limit".into());
    }
    let filters = grep_filters(input)?;
    let default_include = !filters.iter().any(|(include, _)| *include);
    let types = input
        .get("type")
        .map(|_| type_filter(text(input, "type")?))
        .transpose()?;
    let base = path;
    let multiline = flag(input, "multiline", false)?;
    let (before, after) = if let Some(key) = ["context", "-C"].into_iter().find(|k| input.get(*k).is_some()) {
        let both = number(input, key, 0)?;
        (both, both)
    } else {
        (number(input, "-B", 0)?, number(input, "-A", 0)?)
    };
    let regex = RegexBuilder::new(pattern)
        .multi_line(multiline)
        .dot_matches_new_line(multiline)
        .crlf(multiline)
        .case_insensitive(flag(input, "-i", false)?)
        .size_limit(1024 * 1024)
        .dfa_size_limit(1024 * 1024)
        .build()
        .map_err(|e| e.to_string())?;
    let mode = if input.get("output_mode").is_some() {
        text(input, "output_mode")?
    } else {
        "files_with_matches"
    };
    if !matches!(mode, "files_with_matches" | "content" | "count") {
        return Err("Invalid output_mode".into());
    }
    let numbered = flag(input, "-n", true)?;
    let limit = match number(input, "head_limit", 250)? {
        0 => MAX_ROWS,
        n => n.min(MAX_ROWS),
    };
    let mut skip = number(input, "offset", 0)?;
    let mut emitted = 0;
    let mut emit = |row: &str| {
        if skip > 0 {
            skip -= 1;
            return true;
        }
        if emitted == limit {
            output.truncated = true;
            return false;
        }
        emitted += 1;
        output.line(row)
    };
    scan.files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut remaining = MAX_SCAN_BYTES;
    let mut partial = false;
    for (path, meta) in scan.files {
        active(cancel)?;
        let basename = Path::new(path.file_name().ok_or("Missing name")?);
        let relative = path
            .strip_prefix(&base)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(basename);
        if types.as_ref().is_some_and(|t| !t.is_match(basename))
            || !filters
                .iter()
                .rev()
                .find(|(_, m)| matches_glob(Some(m), relative))
                .map_or(default_include, |(include, _)| *include)
        {
            continue;
        }
        if remaining == 0 {
            partial = true;
            break;
        }
        if meta.len() > remaining.min(MAX_FILE) as u64 {
            partial = true;
            continue;
        }
        let Ok(path) = workspace.resolve(&path, false) else {
            partial = true;
            continue;
        };
        let Ok(data) = bytes(&path, remaining.min(MAX_FILE)) else {
            partial = true;
            continue;
        };
        remaining -= data.len();
        let Ok(content) = utf8(&data) else {
            continue;
        };
        let label = path.strip_prefix(&workspace.canonical).unwrap_or(&path).display();
        if mode == "files_with_matches" {
            let found = if multiline {
                regex.is_match(content)
            } else {
                content
                    .lines()
                    .any(|line| cancel.load(Ordering::Acquire) || regex.is_match(line))
            };
            active(cancel)?;
            if found && !emit(&label.to_string()) {
                break;
            }
            continue;
        }
        let hits = matching_lines(content, &regex, multiline, cancel)?;
        if mode == "count" {
            let count = hits.iter().filter(|hit| **hit).count();
            if count > 0 && !emit(&format!("{label}:{count}")) {
                break;
            }
            continue;
        }
        let mut matches = hits
            .iter()
            .enumerate()
            .filter_map(|(i, hit)| hit.then_some(i))
            .peekable();
        let mut until = 0;
        for (i, line) in content.lines().enumerate() {
            active(cancel)?;
            if hits[i] {
                matches.next();
                until = (i + 1).saturating_add(after);
            } else if i >= until && matches.peek().is_none_or(|next| *next > i.saturating_add(before)) {
                continue;
            }
            let sep = if hits[i] { ':' } else { '-' };
            let row = if numbered {
                format!("{label}{sep}{}{sep}{line}", i + 1)
            } else {
                format!("{label}{sep}{line}")
            };
            if !emit(&row) {
                return Ok(output.finish());
            }
        }
    }
    active(cancel)?;
    output.truncated |= partial;
    Ok(output.finish())
}

const MAX_READS: usize = 256;
type ReadSnapshots = VecDeque<(PathBuf, [u8; 32])>;

fn remember_read(reads: &mut ReadSnapshots, path: PathBuf, data: &[u8]) {
    remember_digest(reads, path, Sha256::digest(data).into());
}

fn remember_digest(reads: &mut ReadSnapshots, path: PathBuf, digest: [u8; 32]) {
    reads.retain(|(key, _)| key != &path);
    if reads.len() == MAX_READS {
        reads.pop_front();
    }
    reads.push_back((path, digest));
}

fn require_read(reads: &ReadSnapshots, path: &Path) -> Result<Vec<u8>, String> {
    let (_, expected) = reads
        .iter()
        .find(|(key, _)| key == path)
        .ok_or("Read the existing file before modifying it")?;
    let data = bytes(path, MAX_FILE)?;
    let actual: [u8; 32] = Sha256::digest(&data).into();
    if actual != *expected {
        return Err("File changed since the last Read; Read it again".into());
    }
    Ok(data)
}

fn notebook_edit(
    workspace: &Workspace<'_>,
    reads: &mut ReadSnapshots,
    input: &Value,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let fields = input.as_object().ok_or("Expected a NotebookEdit object")?;
    if fields.keys().any(|key| {
        !matches!(
            key.as_str(),
            "notebook_path" | "cell_id" | "new_source" | "cell_type" | "edit_mode"
        )
    }) {
        return Err("Unexpected NotebookEdit field".into());
    }
    let optional = |key| input.get(key).map(|_| text(input, key)).transpose();
    let source = text(input, "new_source")?;
    let mode = optional("edit_mode")?.unwrap_or("replace");
    let kind = optional("cell_type")?;
    let id = optional("cell_id")?.filter(|id| !id.is_empty());
    if !matches!(mode, "replace" | "insert" | "delete") {
        return Err("Invalid NotebookEdit mode".into());
    }
    if kind.is_some_and(|kind| !matches!(kind, "code" | "markdown")) {
        return Err("Invalid NotebookEdit cell type".into());
    }
    if source.len() > MAX_FILE {
        return Err("Notebook source exceeds the byte limit".into());
    }
    if mode == "insert" && kind.is_none() {
        return Err("Cell type is required for insertion".into());
    }
    if mode != "insert" && id.is_none() {
        return Err("Cell ID is required for replacement or deletion".into());
    }
    let raw = Path::new(text(input, "notebook_path")?);
    // Upstream documents absolute paths but also resolves relative paths against cwd.
    if !raw
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ipynb"))
    {
        return Err("Expected a Jupyter notebook (.ipynb) path".into());
    }
    let path = workspace.resolve(raw, false)?;
    let original = require_read(reads, &path)?;
    let content = utf8(&original)?;
    let mut notebook: Value = serde_json::from_str(content).map_err(|e| format!("Invalid notebook JSON: {e}"))?;
    if notebook["nbformat"].as_u64() != Some(4) {
        return Err("Expected a Jupyter nbformat 4 notebook".into());
    }
    let uses_ids = notebook["nbformat_minor"].as_u64().unwrap_or_default() >= 5;
    let cells = notebook["cells"]
        .as_array_mut()
        .ok_or("Expected a notebook cells array")?;
    let index = if let Some(id) = id {
        cells
            .iter()
            .position(|cell| cell["id"].as_str() == Some(id))
            .or_else(|| {
                let digits = id.strip_prefix("cell-")?;
                if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return None;
                }
                digits.parse::<usize>().ok().filter(|&i| i < cells.len())
            })
            .ok_or("Notebook cell ID or index not found")?
    } else {
        0
    };
    let label = match mode {
        "insert" => {
            let index = if id.is_some() { index + 1 } else { index };
            let mut cell = json!({"cell_type": kind, "source": source, "metadata": {}});
            let label = if uses_ids {
                let id = uuid::Uuid::new_v4().simple().to_string();
                cell["id"] = json!(id);
                id
            } else {
                format!("cell-{index}")
            };
            if kind == Some("code") {
                cell["execution_count"] = Value::Null;
                cell["outputs"] = json!([]);
            }
            cells.insert(index, cell);
            label
        }
        _ => {
            let label = cells[index]["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("cell-{index}"));
            if mode == "delete" {
                cells.remove(index);
            } else {
                let cell = cells[index].as_object_mut().ok_or("Expected a notebook cell object")?;
                let target_kind = kind
                    .or_else(|| cell.get("cell_type").and_then(Value::as_str))
                    .ok_or("Missing notebook cell type")?;
                if !matches!(target_kind, "code" | "markdown" | "raw") {
                    return Err("Invalid notebook cell type".into());
                }
                let is_code = target_kind == "code";
                cell.insert("cell_type".into(), json!(target_kind));
                cell.insert("source".into(), json!(source));
                if is_code {
                    cell.remove("attachments");
                    cell.insert("execution_count".into(), Value::Null);
                    cell.insert("outputs".into(), json!([]));
                } else {
                    cell.remove("execution_count");
                    cell.remove("outputs");
                }
            }
            label
        }
    };

    struct BoundedJson(Vec<u8>);
    impl Write for BoundedJson {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() > MAX_FILE - self.0.len() {
                return Err(io::Error::other("Edited notebook exceeds the byte limit"));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = BoundedJson(Vec::new());
    serde_json::to_writer_pretty(&mut output, &notebook).map_err(|e| e.to_string())?;
    let formatted = utf8(&output.0)?;
    let updated = if content.contains("\r\n") {
        std::borrow::Cow::Owned(formatted.replace('\n', "\r\n"))
    } else {
        std::borrow::Cow::Borrowed(formatted)
    };
    replace(workspace, &path, &updated, Some(&original), cancel)?;
    remember_read(reads, path, updated.as_bytes());

    let verb = match mode {
        "insert" => "Inserted",
        "delete" => "Deleted",
        _ => "Updated",
    };
    let mut result = format!("{verb} cell {label}");
    if mode != "delete" {
        result.push_str(" with ");
        result.push_str(source);
    }
    if result.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT - TRUNCATED.len() - 1;
        while !result.is_char_boundary(end) {
            end -= 1;
        }
        result.truncate(end);
        result.push('\n');
        result.push_str(TRUNCATED);
    }
    Ok(result)
}

#[derive(Default)]
pub struct Files {
    reads: ReadSnapshots,
    notebook_reads: ReadSnapshots,
    // OpenClaude FileReadTool/readDedup.ts. Keep only the last complete
    // requested range and digest per path, not another copy of file text.
    visible: VecDeque<ReadRange>,
}
struct ReadRange {
    path: PathBuf,
    digest: [u8; 32],
    start: usize,
    limit: usize,
    full_lines: usize,
}

impl Files {
    /// Returns structured image or notebook content, or None for the text reader.
    #[cfg(test)]
    pub fn read_media(&mut self, root: &Path, input: &Value) -> Result<Option<Value>, String> {
        self.media(root, input, &AtomicBool::new(false))
    }

    pub fn media(&mut self, root: &Path, input: &Value, cancel: &AtomicBool) -> Result<Option<Value>, String> {
        read_media(root, input, &mut self.notebook_reads, cancel)
    }

    #[cfg(test)]
    pub fn run(&mut self, root: &Path, name: &str, input: &Value) -> Result<String, String> {
        self.run_cancellable(root, name, input, &AtomicBool::new(false))
    }

    pub fn run_cancellable(
        &mut self,
        root: &Path,
        name: &str,
        input: &Value,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        active(cancel)?;
        let workspace = Workspace::new(root)?;
        match name {
            "Read" => {
                let offset = number(input, "offset", 1)?.max(1);
                let limit = number(input, "limit", default_lines())?;
                if !(1..=MAX_ROWS).contains(&limit) {
                    return Err("Invalid Read limit".into());
                }
                let path = workspace.resolve(Path::new(text(input, "file_path")?), false)?;
                let data = bytes(&path, MAX_FILE)?;
                let content = utf8(&data)?;
                let digest: [u8; 32] = Sha256::digest(&data).into();
                active(cancel)?;
                if self.visible.iter().any(|r| {
                    r.path == path
                        && r.digest == digest
                        && ((r.start == offset && r.limit == limit) || offset <= r.full_lines)
                }) {
                    remember_digest(&mut self.reads, path, digest);
                    return Ok(UNCHANGED.into());
                }
                let (output, complete) = numbered_text(content, offset, limit)?;
                active(cancel)?;
                if !content.is_empty() && offset > content.lines().count() {
                    return Ok(output);
                }
                remember_digest(&mut self.reads, path.clone(), digest);
                self.visible.retain(|r| r.path != path);
                if complete {
                    if self.visible.len() == MAX_READS {
                        self.visible.pop_front();
                    }
                    let full_lines = if offset == 1 && input.get("limit").is_none() {
                        content.lines().count().min(limit + 1)
                    } else {
                        0
                    };
                    self.visible.push_back(ReadRange {
                        path,
                        digest,
                        start: offset,
                        limit,
                        full_lines: if full_lines <= limit { full_lines } else { 0 },
                    });
                }
                Ok(output)
            }
            "Write" => {
                let path = workspace.resolve(Path::new(text(input, "file_path")?), true)?;
                let original = match fs::symlink_metadata(&path) {
                    Ok(_) => Some(require_read(&self.reads, &path)?),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(io_error(e)),
                };
                let result = replace(&workspace, &path, text(input, "content")?, original.as_deref(), cancel)?;
                self.reads.retain(|(key, _)| key != &path);
                self.visible.retain(|r| r.path != path);
                Ok(result)
            }
            "Edit" => {
                let old = text(input, "old_string")?;
                let new = text(input, "new_string")?;
                if old == new {
                    return Err("Edit requires a different new_string".into());
                }
                let path = workspace.resolve(Path::new(text(input, "file_path")?), old.is_empty())?;
                if old.is_empty() && !path.try_exists().map_err(io_error)? {
                    return replace(&workspace, &path, new, None, cancel);
                }
                let original = require_read(&self.reads, &path)?;
                let content = utf8(&original)?;
                if old.is_empty() {
                    if !content.trim().is_empty() {
                        return Err("Cannot create a file over existing content".into());
                    }
                    let result = replace(&workspace, &path, new, Some(&original), cancel)?;
                    self.reads.retain(|(key, _)| key != &path);
                    self.visible.retain(|r| r.path != path);
                    return Ok(result);
                }
                let count = content.matches(old).count();
                if count == 0 || (count != 1 && !flag(input, "replace_all", false)?) {
                    return Err(format!("Expected a unique match; found {count}"));
                }
                if new
                    .len()
                    .saturating_mul(count)
                    .saturating_add(content.len() - count * old.len())
                    > MAX_FILE
                {
                    return Err("Edited content would exceed the byte limit".into());
                }
                let result = replace(&workspace, &path, &content.replace(old, new), Some(&original), cancel)?;
                self.reads.retain(|(key, _)| key != &path);
                self.visible.retain(|r| r.path != path);
                Ok(result)
            }
            "NotebookEdit" => notebook_edit(&workspace, &mut self.notebook_reads, input, cancel),
            "Grep" | "Glob" => search(&workspace, name, input, cancel),
            _ => Err(format!("Unknown file tool: {name}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, name: &str, input: &Value) -> Result<String, String> {
        Files::default().run(root, name, input)
    }

    fn read_media(root: &Path, input: &Value) -> Result<Option<Value>, String> {
        Files::default().read_media(root, input)
    }

    #[test]
    fn notebook_edits_reject_unread_stale_outside_and_oversized_changes() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("work");
        fs::create_dir(&workspace).unwrap();
        let path = workspace.join("a.ipynb");
        let outside = dir.path().join("a.ipynb");
        let fixture = r#"{"nbformat":4,"nbformat_minor":4,"metadata":{},"cells":[{"cell_type":"markdown","metadata":{},"source":"before"}]}"#;
        fs::write(&path, fixture).unwrap();
        fs::write(&outside, fixture).unwrap();
        let mut files = Files::default();
        let read = json!({"file_path":path});
        let edit = json!({"notebook_path":path,"cell_id":"cell-0","new_source":"after"});
        assert!(files.run(&workspace, "NotebookEdit", &edit).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), fixture);
        files.read_media(&workspace, &read).unwrap();
        let changed = fixture.replace("before", "manual");
        fs::write(&path, &changed).unwrap();
        assert!(files.run(&workspace, "NotebookEdit", &edit).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
        files.read_media(&workspace, &read).unwrap();
        let mut oversized = edit.clone();
        oversized["new_source"] = json!("\\".repeat(MAX_FILE / 2));
        assert!(files.run(&workspace, "NotebookEdit", &oversized).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
        let mut escape = edit.clone();
        escape["notebook_path"] = json!(outside);
        assert!(files.run(&workspace, "NotebookEdit", &escape).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), fixture);
        assert!(files
            .run(&workspace, "Write", &json!({"file_path":path,"content":"raw clobber"}))
            .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }

    #[test]
    fn notebook_edit_prefers_actual_ids_and_preserves_untouched_cells() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("a.ipynb");
        let untouched = json!({"id":"first","cell_type":"markdown","source":["line one\n","line two"],"metadata":{}});
        let fixture = json!({"nbformat":4,"nbformat_minor":5,"metadata":{"custom":"preserve"},"cells":[
            untouched,
            {"id":"cell-0","cell_type":"code","metadata":{"tag":1},"source":"old","execution_count":7,"outputs":[{"output_type":"stream","name":"stdout","text":"old output"}]}
        ]});
        fs::write(&path, fixture.to_string()).unwrap();
        let mut files = Files::default();
        let page = files.read_media(root, &json!({"file_path":path})).unwrap().unwrap();
        assert!(page[0]["text"].as_str().unwrap().contains("<cell id=\"cell-0\">old"));
        assert_eq!(
            files
                .run(
                    root,
                    "NotebookEdit",
                    &json!({"notebook_path":path,"cell_id":"cell-0","new_source":"print(1)"})
                )
                .unwrap(),
            "Updated cell cell-0 with print(1)"
        );
        files.run(root, "NotebookEdit", &json!({"notebook_path":path,"cell_id":"cell-0","new_source":"# note","edit_mode":"insert","cell_type":"markdown"})).unwrap();
        let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(updated["metadata"], json!({"custom":"preserve"}));
        assert_eq!(updated["cells"][0], untouched);
        assert_eq!(
            updated["cells"][1],
            json!({"id":"cell-0","cell_type":"code","source":"print(1)","metadata":{"tag":1},"execution_count":null,"outputs":[]})
        );
        let inserted = &updated["cells"][2];
        assert_eq!(inserted["source"], "# note");
        assert_eq!(inserted["cell_type"], "markdown");
        let id = inserted["id"].as_str().unwrap();
        assert_ne!(id, "cell-0");
        assert_ne!(id, "first");
        files
            .run(
                root,
                "NotebookEdit",
                &json!({"notebook_path":path,"cell_id":id,"new_source":"","edit_mode":"delete"}),
            )
            .unwrap();
        let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(updated["cells"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn image_reads_emit_typed_base64_not_text() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures: &[(&str, &str, &[u8])] = &[
            ("sample.PNG", "image/png", b"\x89PNG\r\n\x1a\n"),
            ("sample.jpeg", "image/jpeg", b"\xff\xd8\xff"),
            ("sample.webp", "image/webp", b"RIFF\x04\x00\x00\x00WEBP"),
            ("sample.gif", "image/gif", b"GIF89a"),
        ];
        for &(name, mime, signature) in fixtures {
            fs::write(dir.path().join(name), signature).unwrap();
            let content = read_media(dir.path(), &json!({"file_path":name})).unwrap().unwrap();
            assert_eq!(content.as_array().unwrap().len(), 1);
            let image = &content[0];
            assert_eq!(image["type"], "image");
            assert_eq!(image["source"]["type"], "base64");
            assert_eq!(image["source"]["media_type"].as_str(), Some(mime));
            assert_eq!(
                STANDARD.decode(image["source"]["data"].as_str().unwrap()).unwrap(),
                signature
            );
            assert!(image.get("text").is_none());
        }
        fs::write(dir.path().join("ordinary.txt"), "ordinary text").unwrap();
        assert!(read_media(dir.path(), &json!({"file_path":"ordinary.txt"}))
            .unwrap()
            .is_none());
    }

    #[test]
    fn attachments_bound_decoded_bytes_count_and_complete_ranges() {
        let small = json!(STANDARD.encode(b"GIF89a"));
        let mut data = b"RIFF1234WEBP".to_vec();
        data.resize(MAX_IMAGE, 0);
        let full = json!(STANDARD.encode(&data));
        let mut images = Attachments::from_encoded(std::slice::from_ref(&full)).unwrap();
        assert!(Attachments::from_encoded(&[full, small.clone()]).is_err());
        assert!(Attachments::from_encoded(&vec![small.clone(); 21]).is_err());
        assert!(Attachments::from_encoded(&[json!("bad!")]).is_err());
        assert!(Attachments::from_encoded(&[json!("AAAA")]).is_err());
        let mut range = Value::Array(Attachments::from_encoded(&[small.clone(), small]).unwrap().blocks);
        assert!(images.collect_read(&mut range).is_err());
        assert_eq!(images.blocks.len(), 1);
        assert_eq!(range.as_array().unwrap().len(), 2);
    }

    #[test]
    fn media_read_rejects_mismatches_oversized_files_and_workspace_escape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("workspace")).unwrap();
        fs::write(root.join("outside.gif"), b"GIF89a").unwrap();
        let workspace = root.join("workspace");
        fs::write(workspace.join("mismatch.png"), b"GIF89a").unwrap();
        let mut oversized = File::create(workspace.join("oversized.gif")).unwrap();
        oversized.write_all(b"GIF89a").unwrap();
        oversized.set_len(2 * 1024 * 1024 + 1).unwrap();
        drop(oversized);
        assert!(read_media(&workspace, &json!({"file_path":"../outside.gif"})).is_err());
        assert!(read_media(&workspace, &json!({"file_path":"mismatch.png"})).is_err());
        assert!(read_media(&workspace, &json!({"file_path":"oversized.gif"})).is_err());
    }

    #[test]
    fn notebook_reads_paginate_cells_and_outputs_without_raw_write_authority() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("sample.ipynb"),
            br##"{
            "nbformat": 4, "nbformat_minor": 5, "metadata": {"hidden": "metadata-token"},
            "cells": [
                {"cell_type": "markdown", "source": "# Heading", "attachments": {"x": "attachment-token"}},
                {"cell_type": "code", "source": ["a = ", "1\n", "print(a)"], "outputs": [
                    {"output_type":"stream","text":["one","\n"]},
                    {"output_type":"execute_result","data":{"text/plain":["result"],"text/html":"hidden"}},
                    {"output_type":"error","ename":"Error","evalue":"bad","traceback":["line1","line2"]}
                ]}
            ]
        }"##,
        )
        .unwrap();
        let first = read_media(root, &json!({"file_path":"sample.ipynb", "limit":1}))
            .unwrap()
            .unwrap();
        let first_text = first[0]["text"].as_str().unwrap();
        assert!(first_text
            .starts_with("<cell id=\"cell-0\"><cell_type>markdown</cell_type># Heading</cell id=\"cell-0\">\n"));
        assert!(first_text.ends_with(TRUNCATED));
        assert!(!first_text.contains("attachment-token"));
        let second = read_media(root, &json!({"file_path":"sample.ipynb", "offset":1}))
            .unwrap()
            .unwrap();
        assert_eq!(
            second,
            json!([{"type":"text", "text":"<cell id=\"cell-1\">a = 1\nprint(a)</cell id=\"cell-1\">\n\none\n\n\nresult\n\nError: bad\nline1\nline2\n"}])
        );
        assert!(run(
            root,
            "Write",
            &json!({"file_path":"sample.ipynb", "content":"replacement"})
        )
        .is_err());
        assert!(read_media(root, &json!({"file_path":"sample.ipynb", "limit":0})).is_err());
        assert!(read_media(root, &json!({"file_path":"sample.ipynb", "offset":2})).is_err());
        let large =
            json!({"outputs":[{"output_type":"stream","text":"x".repeat(10_000)},{"output_type":"stream","text":"y"}]});
        assert_eq!(
            cell_outputs(&large, true).unwrap(),
            ("\n[Outputs are too large to include]".into(), None)
        );
        fs::write(root.join("bad.ipynb"), br#"{"nbformat":4,"cells":{}}"#).unwrap();
        assert!(read_media(root, &json!({"file_path":"bad.ipynb"})).is_err());
    }

    #[test]
    fn edits_are_unique_and_preserve_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut files = Files::default();
        files
            .run(
                root,
                "Write",
                &json!({"file_path":"a","content":"first\r\nhi\r\nhi\r\n"}),
            )
            .unwrap();
        files.run(root, "Read", &json!({"file_path":"a"})).unwrap();
        assert!(files
            .run(
                root,
                "Edit",
                &json!({"file_path":"a","old_string":"hi","new_string":"bye"})
            )
            .unwrap_err()
            .contains("unique"));
        files
            .run(
                root,
                "Edit",
                &json!({"file_path":"a","old_string":"hi","new_string":"bye","replace_all":true}),
            )
            .unwrap();
        assert_eq!(fs::read(root.join("a")).unwrap(), b"first\r\nbye\r\nbye\r\n");
        assert!(files
            .run(root, "Read", &json!({"file_path":"a","offset":2,"limit":1}))
            .unwrap()
            .starts_with("     2→bye\n"));
    }

    #[test]
    fn read_dedup_requires_covered_content_and_current_bytes() {
        assert_eq!(read_default(Some("42")), 42);
        assert_eq!(read_default(Some("0")), MAX_ROWS);
        assert_eq!(read_default(Some("99999")), MAX_ROWS);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut files = Files::default();
        let path = root.join("a");
        fs::write(&path, "abc\ndef").unwrap();
        let first = json!({"file_path":"a","limit":1});
        let second = json!({"file_path":"a","offset":2});
        assert!(files.run(root, "Read", &first).unwrap().contains("abc"));
        assert_eq!(files.run(root, "Read", &first).unwrap(), UNCHANGED);
        assert!(files.run(root, "Read", &second).unwrap().contains("def"));
        let full = json!({"file_path":"a"});
        assert!(files.run(root, "Read", &full).unwrap().contains("abc"));
        assert_eq!(files.run(root, "Read", &second).unwrap(), UNCHANGED);
        fs::write(&path, "abc\nxyz").unwrap();
        assert!(files.run(root, "Read", &second).unwrap().contains("xyz"));
        fs::write(&path, "z".repeat(MAX_OUTPUT)).unwrap();
        assert!(files.run(root, "Read", &full).is_err());
        assert!(files
            .run(root, "Write", &json!({"file_path":"a","content":"wrong"}))
            .is_err());
    }

    #[test]
    fn text_read_continuation_does_not_skip_or_duplicate_lines() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("a"), "first\r\n\r\nthird\r\n").unwrap();
        for offset in [0, 1] {
            let page = run(root, "Read", &json!({"file_path":"a","offset":offset,"limit":2})).unwrap();
            assert!(page.starts_with("     1→first\n     2→\n"));
            assert!(page.contains("lines 1–2 of 3; next offset: 3"));
        }
        assert_eq!(
            run(root, "Read", &json!({"file_path":"a","offset":3})).unwrap(),
            "     3→third"
        );
        assert!(run(root, "Read", &json!({"file_path":"a","offset":4}))
            .unwrap()
            .contains("shorter than"));
    }

    #[test]
    fn text_read_byte_cap_keeps_whole_lines_and_reports_resume_offset() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let long = "é".repeat(20_000);
        fs::write(root.join("a"), format!("{long}\n{long}\nend")).unwrap();
        let page = run(root, "Read", &json!({"file_path":"a"})).unwrap();
        assert!(page.len() <= MAX_OUTPUT);
        assert_eq!(page.lines().next().unwrap(), format!("     1→{long}"));
        assert!(page.contains("byte limit reached: showing lines 1–1 of 3; next offset: 2"));
        let next = run(root, "Read", &json!({"file_path":"a","offset":2})).unwrap();
        assert_eq!(next, format!("     2→{long}\n     3→end"));
    }

    #[test]
    fn guidance_reads_preserve_raw_text_without_granting_edit_authority() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let original = "# Heading\r\n\r\n  indented\r\n";
        fs::write(root.join("CLAUDE.md"), original).unwrap();
        assert_eq!(read_raw_text(root, Path::new("CLAUDE.md")).unwrap(), original);
        assert!(read_raw_text(root, Path::new("../CLAUDE.md")).is_err());
        assert!(run(
            root,
            "Edit",
            &json!({"file_path":"CLAUDE.md","old_string":"Heading","new_string":"Changed"})
        )
        .is_err());
        assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), original);
    }

    #[test]
    fn mutation_requires_fresh_read_and_new_write_cannot_clobber() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join("a");
        let read = json!({"file_path":"a"});
        let write = json!({"file_path":"a","content":"new"});
        let edit = json!({"file_path":"a","old_string":"was","new_string":"new"});
        let mut files = Files::default();
        fs::write(&path, "was").unwrap();
        assert!(files.run(root, "Write", &write).is_err());
        assert!(files.run(root, "Edit", &edit).is_err());
        files.run(root, "Read", &read).unwrap();
        fs::write(&path, "was changed").unwrap();
        assert!(files.run(root, "Write", &write).is_err());
        assert!(files.run(root, "Edit", &edit).is_err());
        let workspace = Workspace {
            supplied: root,
            canonical: fs::canonicalize(root).unwrap(),
        };
        let canonical_path = workspace.resolve(Path::new("a"), false).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(replace(&workspace, &canonical_path, "new", None, &cancel).is_err());
        assert!(replace(&workspace, &canonical_path, "new", Some(b"was"), &cancel).is_err());
        cancel.store(true, Ordering::Release);
        assert_eq!(
            replace(&workspace, &canonical_path, "new", Some(b"was changed"), &cancel).unwrap_err(),
            "Cancelled"
        );
        assert_eq!(repo_walk(root, &cancel).unwrap_err(), "Cancelled");
        assert_eq!(
            search(&workspace, "Grep", &json!({"pattern":"was"}), &cancel).unwrap_err(),
            "Cancelled"
        );
        assert_eq!(
            matching_lines("was", &regex::Regex::new("was").unwrap(), false, &cancel).unwrap_err(),
            "Cancelled"
        );
        assert_eq!(fs::read(&path).unwrap(), b"was changed");
        files.run(root, "Read", &read).unwrap();
        files.run(root, "Write", &write).unwrap();
        assert!(files.run(root, "Write", &write).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn grep_pages_context_after_filtering_and_multiline_matching() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["a.rs", "b.rs", "a.py"] {
            fs::write(root.join(name), "before\r\nstart\r\nend\r\nafter\r\nextra").unwrap();
        }
        let mut input = json!({"pattern":"start.*end","multiline":true,"type":"rust","glob":"*.rs,*.py !b.rs","context":1,"-C":2,"output_mode":"content"});
        assert_eq!(
            run(root, "Grep", &input).unwrap(),
            "a.rs-1-before\na.rs:2:start\na.rs:3:end\na.rs-4-after\n"
        );
        input["offset"] = json!(1);
        input["head_limit"] = json!(2);
        assert_eq!(
            run(root, "Grep", &input).unwrap(),
            format!("a.rs:2:start\na.rs:3:end\n{TRUNCATED}")
        );
        input["multiline"] = json!(false);
        assert_eq!(run(root, "Grep", &input).unwrap(), "");
        let tools = crate::codex_schema::tools(&schemas(true));
        let spec = &tools.iter().find(|t| t["name"] == "Grep").unwrap()["parameters"]["properties"];
        assert_eq!(spec["pattern"]["type"], "string");
        assert_eq!(spec["context"]["type"], json!(["integer", "null"]));
        assert!(spec["output_mode"]["enum"].as_array().unwrap().contains(&Value::Null));
    }

    #[test]
    fn edit_creation_cannot_clobber_or_use_an_out_of_range_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Files::default();
        let input = json!({"file_path":"a","old_string":"","new_string":"one"});
        files.run(dir.path(), "Edit", &input).unwrap();
        files
            .run(dir.path(), "Read", &json!({"file_path":"a","offset":2}))
            .unwrap();
        assert!(files
            .run(dir.path(), "Write", &json!({"file_path":"a","content":"two"}))
            .is_err());
        files.run(dir.path(), "Read", &json!({"file_path":"a"})).unwrap();
        assert!(files.run(dir.path(), "Edit", &input).is_err());
        assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"one");
    }

    #[test]
    fn rejects_escape_and_supports_glob_and_grep() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/a.txt"), "No\nYES\n").unwrap();
        assert!(run(root, "Write", &json!({"file_path":"../escape","content":"no"})).is_err());
        assert!(run(root, "Glob", &json!({"pattern":"**/*.txt"}))
            .unwrap()
            .contains("a.txt"));
        assert!(run(
            root,
            "Grep",
            &json!({"pattern":"yes","glob":"*.txt","-i":true,"output_mode":"content"})
        )
        .unwrap()
        .contains("a.txt:2:YES"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_for_read_write_and_search() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(run(dir.path(), "Read", &json!({"file_path":"link/secret.txt"})).is_err());
        assert!(run(dir.path(), "Write", &json!({"file_path":"link/new","content":"no"})).is_err());
        assert!(!run(dir.path(), "Glob", &json!({"pattern":"**/*.txt"}))
            .unwrap()
            .contains("secret"));
    }
}
