// Ported from OpenClaude 0.39.0:
// https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/tools/LSPTool
// Files: formatters.ts, LSPTool.ts, symbolContext.ts, UI.tsx

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

const MAX_FORMATTED_BYTES: usize = 16 * 1024 * 1024;
const MAX_SYMBOL_DEPTH: usize = 128;
const MAX_SYMBOL_SCAN_BYTES: usize = 64 * 1024;
const MAX_SYMBOL_CHARS: usize = 30;

struct BoundedBuf {
    inner: String,
    limit: usize,
}

impl BoundedBuf {
    fn new(limit: usize) -> Self {
        Self {
            inner: String::new(),
            limit,
        }
    }

    fn push_str(&mut self, s: &str) -> Result<(), String> {
        if self.inner.len().saturating_add(s.len()) > self.limit {
            return Err(format!("Formatted LSP output exceeds {} byte limit", self.limit));
        }
        self.inner.push_str(s);
        Ok(())
    }

    fn push_fmt(&mut self, args: std::fmt::Arguments<'_>) -> Result<(), String> {
        let mut tmp = String::new();
        let _ = tmp.write_fmt(args);
        self.push_str(&tmp)
    }

    fn into_string(self) -> String {
        self.inner
    }
}

struct OperationLabel {
    singular: &'static str,
    plural: &'static str,
    special: Option<&'static str>,
}

fn operation_label(operation: &str) -> Option<OperationLabel> {
    match operation {
        "goToDefinition" => Some(OperationLabel {
            singular: "definition",
            plural: "definitions",
            special: None,
        }),
        "findReferences" => Some(OperationLabel {
            singular: "reference",
            plural: "references",
            special: None,
        }),
        "documentSymbol" | "workspaceSymbol" => Some(OperationLabel {
            singular: "symbol",
            plural: "symbols",
            special: None,
        }),
        "hover" => Some(OperationLabel {
            singular: "hover info",
            plural: "hover info",
            special: Some("available"),
        }),
        "goToImplementation" => Some(OperationLabel {
            singular: "implementation",
            plural: "implementations",
            special: None,
        }),
        "prepareCallHierarchy" => Some(OperationLabel {
            singular: "call item",
            plural: "call items",
            special: None,
        }),
        "incomingCalls" => Some(OperationLabel {
            singular: "caller",
            plural: "callers",
            special: None,
        }),
        "outgoingCalls" => Some(OperationLabel {
            singular: "callee",
            plural: "callees",
            special: None,
        }),
        _ => None,
    }
}

fn format_summary(operation: &str, result_count: usize, file_count: usize) -> Result<String, String> {
    let label = operation_label(operation).ok_or_else(|| format!("Unknown LSP operation: {operation}"))?;
    let mut summary = if operation == "hover" && result_count > 0 {
        match label.special {
            Some(special) => format!("Hover info {special}"),
            None => format!("Found {result_count} {}", label.singular),
        }
    } else {
        let count_label = if result_count == 1 {
            label.singular
        } else {
            label.plural
        };
        format!("Found {result_count} {count_label}")
    };
    if file_count > 1 {
        let _ = write!(summary, " across {file_count} files");
    }
    Ok(summary)
}

fn symbol_kind_to_str(kind: u64) -> &'static str {
    match kind {
        1 => "File",
        2 => "Module",
        3 => "Namespace",
        4 => "Package",
        5 => "Class",
        6 => "Method",
        7 => "Property",
        8 => "Field",
        9 => "Constructor",
        10 => "Enum",
        11 => "Interface",
        12 => "Function",
        13 => "Variable",
        14 => "Constant",
        15 => "String",
        16 => "Number",
        17 => "Boolean",
        18 => "Array",
        19 => "Object",
        20 => "Key",
        21 => "Null",
        22 => "EnumMember",
        23 => "Struct",
        24 => "Event",
        25 => "Operator",
        26 => "TypeParameter",
        _ => "Unknown",
    }
}

fn plural_word(count: usize, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

#[derive(Clone, Copy)]
struct Pos {
    line: u64,
    character: u64,
}

fn parse_pos(range: &Value) -> Option<Pos> {
    let start = range.get("start")?;
    let line = start.get("line")?.as_u64()?;
    let character = start.get("character")?.as_u64()?;
    Some(Pos {
        line: line.saturating_add(1),
        character: character.saturating_add(1),
    })
}

struct ResolvedLocation {
    path: String,
    pos: Pos,
}

fn resolve_location(item: &Value, path_fn: &mut impl FnMut(&str) -> Option<String>) -> Option<ResolvedLocation> {
    let obj = item.as_object()?;
    let (uri, range) = if let Some(target_uri) = obj.get("targetUri").and_then(Value::as_str) {
        let range = obj
            .get("targetSelectionRange")
            .filter(|v| !v.is_null())
            .or_else(|| obj.get("targetRange"))?;
        (target_uri, range)
    } else {
        let uri = obj.get("uri").and_then(Value::as_str)?;
        let range = obj.get("range")?;
        (uri, range)
    };
    if uri.is_empty() {
        return None;
    }
    let pos = parse_pos(range)?;
    let display = path_fn(uri)?;
    Some(ResolvedLocation { path: display, pos })
}

fn collect_locations(value: &Value, path_fn: &mut impl FnMut(&str) -> Option<String>) -> Vec<ResolvedLocation> {
    if value.is_null() {
        return Vec::new();
    }
    if let Some(arr) = value.as_array() {
        arr.iter().filter_map(|item| resolve_location(item, path_fn)).collect()
    } else {
        resolve_location(value, path_fn).into_iter().collect()
    }
}

fn count_unique_paths<'a>(paths: impl Iterator<Item = &'a str>) -> usize {
    let unique: HashSet<&'a str> = paths.collect();
    unique.len()
}

fn group_by_path<T>(items: Vec<(String, T)>) -> Vec<(String, Vec<T>)> {
    let mut order: Vec<(String, Vec<T>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (path, item) in items {
        if let Some(&idx) = index.get(&path) {
            order[idx].1.push(item);
        } else {
            let idx = order.len();
            index.insert(path.clone(), idx);
            order.push((path, vec![item]));
        }
    }
    order
}

fn format_definition_like(
    value: &Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let locations = collect_locations(value, path_fn);
    if locations.is_empty() {
        buf.push_str(
            "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server.",
        )?;
        return Ok((0, 0));
    }
    let file_count = count_unique_paths(locations.iter().map(|l| l.path.as_str()));
    if locations.len() == 1 {
        let loc = &locations[0];
        buf.push_fmt(format_args!(
            "Defined in {}:{}:{}",
            loc.path, loc.pos.line, loc.pos.character
        ))?;
    } else {
        buf.push_fmt(format_args!("Found {} definitions:", locations.len()))?;
        for loc in &locations {
            buf.push_fmt(format_args!("\n  {}:{}:{}", loc.path, loc.pos.line, loc.pos.character))?;
        }
    }
    Ok((locations.len(), file_count))
}

fn format_references(
    value: &Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let locations = collect_locations(value, path_fn);
    if locations.is_empty() {
        buf.push_str(
            "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace.",
        )?;
        return Ok((0, 0));
    }
    let count = locations.len();
    if count == 1 {
        let loc = &locations[0];
        buf.push_fmt(format_args!(
            "Found 1 reference:\n  {}:{}:{}",
            loc.path, loc.pos.line, loc.pos.character
        ))?;
        return Ok((1, 1));
    }
    let grouped = group_by_path(locations.into_iter().map(|l| (l.path, l.pos)).collect());
    let file_count = grouped.len();
    buf.push_fmt(format_args!("Found {count} references across {file_count} files:"))?;
    for (file_path, positions) in &grouped {
        buf.push_fmt(format_args!("\n\n{file_path}:"))?;
        for pos in positions {
            buf.push_fmt(format_args!("\n  Line {}:{}", pos.line, pos.character))?;
        }
    }
    Ok((count, file_count))
}

fn write_markup_text(contents: &Value, buf: &mut BoundedBuf) -> Result<(), String> {
    if let Some(s) = contents.as_str() {
        return buf.push_str(s);
    }
    if let Some(arr) = contents.as_array() {
        let mut first = true;
        for item in arr {
            let text = if let Some(s) = item.as_str() {
                Some(s)
            } else {
                item.get("value").and_then(Value::as_str)
            };
            if let Some(t) = text {
                if !first {
                    buf.push_str("\n\n")?;
                }
                buf.push_str(t)?;
                first = false;
            }
        }
        return Ok(());
    }
    if let Some(val) = contents.get("value").and_then(Value::as_str) {
        return buf.push_str(val);
    }
    Ok(())
}

fn format_hover(value: &Value, buf: &mut BoundedBuf) -> Result<(usize, usize), String> {
    let Some(obj) = value.as_object() else {
        buf.push_str(
            "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.",
        )?;
        return Ok((0, 0));
    };
    let Some(contents) = obj.get("contents") else {
        buf.push_str(
            "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.",
        )?;
        return Ok((0, 0));
    };
    if let Some(pos) = obj.get("range").and_then(parse_pos) {
        buf.push_fmt(format_args!("Hover info at {}:{}:\n\n", pos.line, pos.character))?;
    }
    write_markup_text(contents, buf)?;
    Ok((1, 1))
}

fn write_doc_symbol_node(symbol: &Value, indent: usize, buf: &mut BoundedBuf) -> Result<usize, String> {
    if indent > MAX_SYMBOL_DEPTH {
        return Err(format!(
            "DocumentSymbol nesting exceeds maximum depth of {MAX_SYMBOL_DEPTH}"
        ));
    }
    let Some(obj) = symbol.as_object() else {
        return Ok(0);
    };
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = obj
        .get("kind")
        .and_then(Value::as_u64)
        .map(symbol_kind_to_str)
        .unwrap_or("Unknown");
    let range = obj
        .get("range")
        .or_else(|| obj.get("selectionRange"))
        .and_then(parse_pos);
    let Some(pos) = range else {
        return Ok(0);
    };

    buf.push_str("\n")?;
    for _ in 0..indent {
        buf.push_str("  ")?;
    }
    buf.push_fmt(format_args!("{name} ({kind})"))?;
    if let Some(detail) = obj.get("detail").and_then(Value::as_str) {
        if !detail.is_empty() {
            buf.push_fmt(format_args!(" {detail}"))?;
        }
    }
    buf.push_fmt(format_args!(" - Line {}", pos.line))?;

    let mut count = 1usize;
    if let Some(children) = obj.get("children").and_then(Value::as_array) {
        for child in children {
            count = count.saturating_add(write_doc_symbol_node(child, indent + 1, buf)?);
        }
    }
    Ok(count)
}

fn format_document_symbol(
    value: &Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let Some(arr) = value.as_array() else {
        buf.push_str(
            "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.",
        )?;
        return Ok((0, 0));
    };
    if arr.is_empty() {
        buf.push_str(
            "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.",
        )?;
        return Ok((0, 0));
    }
    let is_symbol_info = arr[0].as_object().is_some_and(|obj| obj.contains_key("location"));
    if is_symbol_info {
        return format_workspace_symbol(value, path_fn, buf);
    }

    let mut body = BoundedBuf::new(buf.limit);
    body.push_str("Document symbols:")?;
    let mut total = 0usize;
    for sym in arr {
        total = total.saturating_add(write_doc_symbol_node(sym, 0, &mut body)?);
    }
    if total == 0 {
        buf.push_str(
            "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.",
        )?;
        return Ok((0, 0));
    }
    buf.push_str(&body.into_string())?;
    Ok((total, 1))
}

struct ResolvedSymbolInfo<'a> {
    name: &'a str,
    kind: &'static str,
    line: u64,
    container: Option<&'a str>,
}

fn format_workspace_symbol(
    value: &Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let items: Vec<(String, ResolvedSymbolInfo<'_>)> = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sym| {
            let obj = sym.as_object()?;
            let loc = obj.get("location")?;
            let resolved = resolve_location(loc, path_fn)?;
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
            let kind = obj
                .get("kind")
                .and_then(Value::as_u64)
                .map(symbol_kind_to_str)
                .unwrap_or("Unknown");
            let container = obj
                .get("containerName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            Some((
                resolved.path,
                ResolvedSymbolInfo {
                    name,
                    kind,
                    line: resolved.pos.line,
                    container,
                },
            ))
        })
        .collect();

    if items.is_empty() {
        buf.push_str(
            "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.",
        )?;
        return Ok((0, 0));
    }

    let total = items.len();
    let grouped = group_by_path(items);
    let file_count = grouped.len();
    buf.push_fmt(format_args!(
        "Found {total} {} in workspace:",
        plural_word(total, "symbol", "symbols")
    ))?;
    for (file_path, symbols) in &grouped {
        buf.push_fmt(format_args!("\n\n{file_path}:"))?;
        for sym in symbols {
            buf.push_fmt(format_args!("\n  {} ({}) - Line {}", sym.name, sym.kind, sym.line))?;
            if let Some(container) = sym.container {
                buf.push_fmt(format_args!(" in {container}"))?;
            }
        }
    }
    Ok((total, file_count))
}

struct ResolvedCallItem<'a> {
    name: &'a str,
    kind: &'static str,
    path: String,
    line: u64,
    detail: Option<&'a str>,
}

fn resolve_call_item<'a>(
    item: &'a Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
) -> Option<ResolvedCallItem<'a>> {
    let obj = item.as_object()?;
    let uri = obj.get("uri").and_then(Value::as_str)?;
    if uri.is_empty() {
        return None;
    }
    let range = obj
        .get("range")
        .or_else(|| obj.get("selectionRange"))
        .and_then(parse_pos)?;
    let display = path_fn(uri)?;
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
    let kind = obj
        .get("kind")
        .and_then(Value::as_u64)
        .map(symbol_kind_to_str)
        .unwrap_or("Unknown");
    let detail = obj.get("detail").and_then(Value::as_str).filter(|s| !s.is_empty());
    Some(ResolvedCallItem {
        name,
        kind,
        path: display,
        line: range.line,
        detail,
    })
}

fn write_call_item(item: &ResolvedCallItem<'_>, buf: &mut BoundedBuf) -> Result<(), String> {
    buf.push_fmt(format_args!(
        "{} ({}) - {}:{}",
        item.name, item.kind, item.path, item.line
    ))?;
    if let Some(detail) = item.detail {
        buf.push_fmt(format_args!(" [{detail}]"))?;
    }
    Ok(())
}

fn format_prepare_call_hierarchy(
    value: &Value,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let items: Vec<ResolvedCallItem<'_>> = if let Some(arr) = value.as_array() {
        arr.iter().filter_map(|item| resolve_call_item(item, path_fn)).collect()
    } else if value.is_object() {
        resolve_call_item(value, path_fn).into_iter().collect()
    } else {
        Vec::new()
    };

    if items.is_empty() {
        buf.push_str("No call hierarchy item found at this position")?;
        return Ok((0, 0));
    }

    let file_count = count_unique_paths(items.iter().map(|i| i.path.as_str()));
    if items.len() == 1 {
        buf.push_str("Call hierarchy item: ")?;
        write_call_item(&items[0], buf)?;
    } else {
        buf.push_fmt(format_args!("Found {} call hierarchy items:", items.len()))?;
        for item in &items {
            buf.push_str("\n  ")?;
            write_call_item(item, buf)?;
        }
    }
    Ok((items.len(), file_count))
}

fn format_calls(
    value: &Value,
    incoming: bool,
    path_fn: &mut impl FnMut(&str) -> Option<String>,
    buf: &mut BoundedBuf,
) -> Result<(usize, usize), String> {
    let target_field = if incoming { "from" } else { "to" };
    let mut entries: Vec<(String, ResolvedCallItem<'_>, Vec<Pos>)> = Vec::new();
    for call in value.as_array().into_iter().flatten() {
        let Some(target) = call.get(target_field) else {
            continue;
        };
        let Some(item) = resolve_call_item(target, path_fn) else {
            continue;
        };
        let sites: Vec<Pos> = call
            .get("fromRanges")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(parse_pos)
            .collect();
        let path = item.path.clone();
        entries.push((path, item, sites));
    }

    if entries.is_empty() {
        if incoming {
            buf.push_str("No incoming calls found (nothing calls this function)")?;
        } else {
            buf.push_str("No outgoing calls found (this function calls nothing)")?;
        }
        return Ok((0, 0));
    }

    let total = entries.len();
    let grouped = group_by_path(entries.into_iter().map(|(p, item, sites)| (p, (item, sites))).collect());
    let file_count = grouped.len();
    let direction = if incoming { "incoming" } else { "outgoing" };
    let site_label = if incoming { "calls at" } else { "called from" };
    buf.push_fmt(format_args!(
        "Found {total} {direction} {}:",
        plural_word(total, "call", "calls")
    ))?;
    for (file_path, calls) in &grouped {
        buf.push_fmt(format_args!("\n\n{file_path}:"))?;
        for (item, sites) in calls {
            buf.push_fmt(format_args!("\n  {} ({}) - Line {}", item.name, item.kind, item.line))?;
            if !sites.is_empty() {
                buf.push_fmt(format_args!(" [{site_label}: "))?;
                for (i, pos) in sites.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ")?;
                    }
                    buf.push_fmt(format_args!("{}:{}", pos.line, pos.character))?;
                }
                buf.push_str("]")?;
            }
        }
    }
    Ok((total, file_count))
}

#[cfg(test)]
pub(super) fn format(
    operation: &str,
    value: &Value,
    path: impl FnMut(&str) -> Option<String>,
) -> Result<String, String> {
    let rendered = project(operation, value, path)?;
    Ok(format!(
        "{}\n{}",
        rendered["summary"].as_str().unwrap(),
        rendered["result"].as_str().unwrap()
    ))
}

pub(super) fn project(
    operation: &str,
    value: &Value,
    mut path: impl FnMut(&str) -> Option<String>,
) -> Result<Value, String> {
    if operation_label(operation).is_none() {
        return Err(format!("Unknown LSP operation: {operation}"));
    }

    let mut body = BoundedBuf::new(MAX_FORMATTED_BYTES);
    let (result_count, file_count) = match operation {
        "goToDefinition" | "goToImplementation" => format_definition_like(value, &mut path, &mut body)?,
        "findReferences" => format_references(value, &mut path, &mut body)?,
        "hover" => format_hover(value, &mut body)?,
        "documentSymbol" => format_document_symbol(value, &mut path, &mut body)?,
        "workspaceSymbol" => format_workspace_symbol(value, &mut path, &mut body)?,
        "prepareCallHierarchy" => format_prepare_call_hierarchy(value, &mut path, &mut body)?,
        "incomingCalls" => format_calls(value, true, &mut path, &mut body)?,
        "outgoingCalls" => format_calls(value, false, &mut path, &mut body)?,
        _ => return Err(format!("Unknown LSP operation: {operation}")),
    };

    let summary = format_summary(operation, result_count, file_count)?;
    let body_str = body.into_string();
    let total_len = summary.len().saturating_add(1).saturating_add(body_str.len());
    if total_len > MAX_FORMATTED_BYTES {
        return Err(format!(
            "Formatted LSP output exceeds {} byte limit",
            MAX_FORMATTED_BYTES
        ));
    }

    Ok(
        serde_json::json!({"operation":operation,"result":super::safe(&body_str),"summary":summary,"resultCount":result_count,"fileCount":file_count}),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Ident,
    Operator,
    Other,
}

fn classify_char(ch: char) -> TokenKind {
    if ch.is_alphanumeric() || matches!(ch, '_' | '$' | '\'' | '!') {
        TokenKind::Ident
    } else if matches!(
        ch,
        '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^' | '~' | '<' | '>' | '='
    ) {
        TokenKind::Operator
    } else {
        TokenKind::Other
    }
}

fn truncate_symbol(sym: &str) -> String {
    let mut chars = sym.chars();
    let mut out = String::new();
    for _ in 0..MAX_SYMBOL_CHARS {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

pub(super) fn symbol(text: &str, line: u64, character: u64) -> Option<String> {
    if line == 0 || character == 0 {
        return None;
    }
    let target_line = usize::try_from(line - 1).ok()?;
    let target_utf16 = usize::try_from(character - 1).ok()?;

    let truncated_window = text.len() > MAX_SYMBOL_SCAN_BYTES;
    let window = if truncated_window {
        let mut end = MAX_SYMBOL_SCAN_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };

    let mut lines = window.split('\n').peekable();
    let mut current_line = 0usize;
    let line_content = loop {
        let seg = lines.next()?;
        if current_line == target_line {
            if truncated_window && lines.peek().is_none() {
                return None;
            }
            break seg.strip_suffix('\r').unwrap_or(seg);
        }
        current_line += 1;
    };

    let mut utf16_offset = 0usize;
    let mut run_kind = TokenKind::Other;
    let mut run_start_byte = 0usize;
    let mut run_start_utf16 = 0usize;

    for (byte_idx, ch) in line_content.char_indices() {
        let kind = classify_char(ch);
        let ch_utf16 = ch.len_utf16();

        if kind != run_kind {
            if run_kind != TokenKind::Other && target_utf16 >= run_start_utf16 && target_utf16 < utf16_offset {
                return Some(truncate_symbol(&line_content[run_start_byte..byte_idx]));
            }
            run_kind = kind;
            run_start_byte = byte_idx;
            run_start_utf16 = utf16_offset;
        }
        utf16_offset += ch_utf16;
    }

    if run_kind != TokenKind::Other && target_utf16 >= run_start_utf16 && target_utf16 < utf16_offset {
        return Some(truncate_symbol(&line_content[run_start_byte..]));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn allow_uri(uri: &str) -> Option<String> {
        uri.strip_prefix("file:///ws/").map(str::to_string)
    }

    #[test]
    fn definition_and_implementation_variants() {
        let link = json!({
            "targetUri": "file:///ws/src/lib.rs",
            "targetRange": { "start": { "line": 9, "character": 0 } },
            "targetSelectionRange": { "start": { "line": 9, "character": 4 } }
        });
        let def = format("goToDefinition", &link, allow_uri).unwrap();
        assert_eq!(def, "Found 1 definition\nDefined in src/lib.rs:10:5");

        let imp = format("goToImplementation", &json!([link]), allow_uri).unwrap();
        assert_eq!(imp, "Found 1 implementation\nDefined in src/lib.rs:10:5");

        let denied = format(
            "goToDefinition",
            &json!({ "uri": "file:///etc/passwd", "range": { "start": { "line": 0, "character": 0 } } }),
            allow_uri,
        )
        .unwrap();
        assert!(denied.starts_with("Found 0 definitions\nNo definition found."));
        assert!(!denied.contains("passwd"));
    }

    #[test]
    fn references_grouping_and_filtering() {
        let refs = json!([
            { "uri": "file:///ws/src/a.rs", "range": { "start": { "line": 1, "character": 2 } } },
            { "uri": "file:///secret/x.rs", "range": { "start": { "line": 0, "character": 0 } } },
            { "uri": "file:///ws/src/b.rs", "range": { "start": { "line": 4, "character": 0 } } }
        ]);
        let out = format("findReferences", &refs, allow_uri).unwrap();
        assert_eq!(
            out,
            "Found 2 references across 2 files\nFound 2 references across 2 files:\n\nsrc/a.rs:\n  Line 2:3\n\nsrc/b.rs:\n  Line 5:1"
        );
    }

    #[test]
    fn hover_variants_and_empty() {
        let h = json!({
            "contents": [{ "language": "rust", "value": "fn foo()" }, "docs"],
            "range": { "start": { "line": 2, "character": 3 } }
        });
        let out = format("hover", &h, allow_uri).unwrap();
        assert_eq!(out, "Hover info available\nHover info at 3:4:\n\nfn foo()\n\ndocs");

        let empty = format("hover", &Value::Null, allow_uri).unwrap();
        assert!(empty.starts_with("Found 0 hover info\nNo hover information available."));
    }

    #[test]
    fn document_and_workspace_symbols() {
        let nested = json!([
            {
                "name": "Foo",
                "kind": 23,
                "detail": "pub struct",
                "range": { "start": { "line": 0, "character": 0 } },
                "children": [
                    { "name": "bar", "kind": 6, "range": { "start": { "line": 2, "character": 4 } } }
                ]
            }
        ]);
        let doc = format("documentSymbol", &nested, allow_uri).unwrap();
        assert_eq!(
            doc,
            "Found 2 symbols\nDocument symbols:\nFoo (Struct) pub struct - Line 1\n  bar (Method) - Line 3"
        );

        let ws = json!([
            {
                "name": "run",
                "kind": 12,
                "containerName": "app",
                "location": { "uri": "file:///ws/src/main.rs", "range": { "start": { "line": 7, "character": 0 } } }
            }
        ]);
        let ws_out = format("workspaceSymbol", &ws, allow_uri).unwrap();
        assert_eq!(
            ws_out,
            "Found 1 symbol\nFound 1 symbol in workspace:\n\nsrc/main.rs:\n  run (Function) - Line 8 in app"
        );
    }

    #[test]
    fn call_hierarchy_and_calls() {
        let prep = json!([{
            "name": "main",
            "kind": 12,
            "detail": "crate::main",
            "uri": "file:///ws/src/main.rs",
            "range": { "start": { "line": 0, "character": 0 } }
        }]);
        let prep_out = format("prepareCallHierarchy", &prep, allow_uri).unwrap();
        assert_eq!(
            prep_out,
            "Found 1 call item\nCall hierarchy item: main (Function) - src/main.rs:1 [crate::main]"
        );

        let incoming = json!([
            {
                "from": {
                    "name": "caller",
                    "kind": 12,
                    "uri": "file:///ws/src/a.rs",
                    "range": { "start": { "line": 3, "character": 0 } }
                },
                "fromRanges": [{ "start": { "line": 4, "character": 8 } }]
            },
            {
                "from": {
                    "name": "denied",
                    "kind": 12,
                    "uri": "file:///denied/x.rs",
                    "range": { "start": { "line": 0, "character": 0 } }
                }
            }
        ]);
        let inc_out = format("incomingCalls", &incoming, allow_uri).unwrap();
        assert_eq!(
            inc_out,
            "Found 1 caller\nFound 1 incoming call:\n\nsrc/a.rs:\n  caller (Function) - Line 4 [calls at: 5:9]"
        );
    }

    #[test]
    fn symbol_extraction_utf16_and_edge_cases() {
        // '😀' is 2 UTF-16 code units, so `foo` starts at 1-based UTF-16 column 4.
        let src = "let s = \"😀\"; foo_bar('static, println!, a += b);";
        assert_eq!(symbol(src, 1, 15), Some("foo_bar".to_string()));
        assert_eq!(symbol(src, 1, 24), Some("'static".to_string()));
        assert_eq!(symbol(src, 1, 35), Some("println!".to_string()));
        assert_eq!(symbol(src, 1, 45), Some("+=".to_string()));
        assert_eq!(symbol(src, 0, 1), None);
        assert_eq!(symbol(src, 1, 0), None);

        let long_ident = "a".repeat(40);
        let extracted = symbol(&long_ident, 1, 5).unwrap();
        assert_eq!(extracted.chars().count(), 30);
        assert!(extracted.ends_with('…'));
    }

    #[test]
    fn rejects_oversized_and_malformed_safely() {
        let huge = json!({ "contents": "x".repeat(MAX_FORMATTED_BYTES + 1) });
        assert!(format("hover", &huge, allow_uri).is_err());
        assert!(format("unknownOp", &Value::Null, allow_uri).is_err());
    }
}
