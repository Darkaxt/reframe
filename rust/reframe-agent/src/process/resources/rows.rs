//! Listed resources of any size: validated and projected range by range, then kept as JSON lines in private spools.
use super::super::frame::json::{Items, Json, JsonText, Watch, ITEM_LIMIT};
use super::super::frame::{storage_error, Spool, SpoolReader, SpoolWriter};
use super::content::{optional_text, required_text};
use super::sanitize::is_timestamp;
use super::RpcError;
use serde_json::{Number, Value};
use std::io::{self, Read, Write};

type Result<T> = std::result::Result<T, RpcError>;

/// Limits of the completion index only. The rows themselves stay complete.
const INDEX_BYTES: usize = 8 * 1024 * 1024;
const INDEX_URI: u64 = 4096;
const INDEX_TEXT: u64 = 512;

fn invalid<T>(message: &str) -> Result<T> {
    Err(RpcError::Invalid(message.into()))
}

fn put(out: &mut impl Write, text: &str) -> Result<()> {
    out.write_all(text.as_bytes()).map_err(storage_error)
}

/// A number JavaScript could hold. Its text is copied into memory, as no useful number is long.
fn number(field: &Json, message: &str) -> Result<Number> {
    match field.value(ITEM_LIMIT) {
        Ok(Value::Number(number)) => Ok(number),
        Err(error @ RpcError::Storage(_)) => Err(error),
        _ => invalid(message),
    }
}

/// Checked annotations without unknown fields.
#[derive(Debug)]
pub(super) struct Annotations {
    pub(super) audience: Option<Json>,
    pub(super) priority: Option<Number>,
    pub(super) last_modified: Option<String>,
}

impl Annotations {
    pub(super) fn parse(field: Option<Json>, watch: Watch) -> Result<Option<Self>> {
        let Some(field) = field else {
            return Ok(None);
        };
        if !field.is_object() {
            return invalid("Invalid MCP resource annotations");
        }
        let [audience, priority, last_modified] = field.fields(["audience", "priority", "lastModified"], watch)?;
        if let Some(audience) = &audience {
            if !audience.is_array() {
                return invalid("Invalid MCP annotation audience");
            }
            for role in audience.items(watch) {
                let role = required_text(Some(role?), "audience")?.prefix(16)?.0;
                if !matches!(role.as_str(), "user" | "assistant") {
                    return invalid("Invalid MCP annotation audience");
                }
            }
        }
        let message = "Invalid MCP annotation priority";
        let priority = priority.map(|field| number(&field, message)).transpose()?;
        let in_range = |number: &Number| number.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n));
        if priority.as_ref().is_some_and(|number| !in_range(number)) {
            return invalid(message);
        }
        let last_modified = optional_text(last_modified, "lastModified")?
            .map(|text| text.within(ITEM_LIMIT))
            .transpose()?;
        if last_modified.as_deref().is_some_and(|text| !is_timestamp(text)) {
            return invalid("Invalid MCP annotation lastModified");
        }
        let empty = audience.is_none() && priority.is_none() && last_modified.is_none();
        Ok((!empty).then_some(Self {
            audience,
            priority,
            last_modified,
        }))
    }

    fn write_json(&self, out: &mut impl Write, watch: Watch) -> Result<()> {
        let mut open = "{";
        if let Some(audience) = &self.audience {
            put(out, "{\"audience\":")?;
            audience.write_json(out, watch)?;
            open = ",";
        }
        if let Some(priority) = &self.priority {
            put(out, &format!("{open}\"priority\":{priority}"))?;
            open = ",";
        }
        if let Some(text) = &self.last_modified {
            put(out, &format!("{open}\"lastModified\":\"{text}\""))?;
        }
        put(out, "}")
    }
}

/// The standard fields `src`, `mimeType`, `sizes` and `theme` of one icon. The client never fetches `src`.
fn icon_fields(icon: &Json, watch: Watch) -> Result<[Option<Json>; 4]> {
    let fields = icon.fields(["src", "mimeType", "sizes", "theme"], watch)?;
    let [src, mime_type, sizes, theme] = &fields;
    required_text(src.clone(), "src")?;
    optional_text(mime_type.clone(), "mimeType")?;
    if let Some(sizes) = sizes {
        if !sizes.is_array() {
            return invalid("Invalid MCP resource icons");
        }
        for size in sizes.items(watch) {
            required_text(Some(size?), "sizes")?;
        }
    }
    if let Some(theme) = optional_text(theme.clone(), "theme")? {
        if !matches!(theme.prefix(16)?.0.as_str(), "light" | "dark") {
            return invalid("Invalid MCP resource icons");
        }
    }
    Ok(fields)
}

/// One listed resource, or the target of a `resource_link`. Every standard field is present in full, as a range of
/// the message or list it came from, so a row costs the same whatever its size.
#[derive(Debug)]
pub(crate) struct ResourceRow {
    /// The connection that answered, never a label from the reply.
    pub server: String,
    pub uri: JsonText,
    pub name: JsonText,
    pub title: Option<JsonText>,
    pub description: Option<JsonText>,
    pub mime_type: Option<JsonText>,
    size: Option<Number>,
    annotations: Option<Annotations>,
    icons: Option<Json>,
    meta: Option<Json>,
}

impl ResourceRow {
    pub(crate) fn parse(server: &str, item: &Json, watch: Watch) -> Result<Self> {
        if !item.is_object() {
            return invalid("Invalid MCP resource item");
        }
        let [uri, name, title, description, mime_type, size, annotations, icons, meta] = item.fields(
            [
                "uri",
                "name",
                "title",
                "description",
                "mimeType",
                "size",
                "annotations",
                "icons",
                "_meta",
            ],
            watch,
        )?;
        let uri = required_text(uri, "uri")?;
        if uri.is_empty() {
            return invalid("Empty MCP field: uri");
        }
        if let Some(icons) = &icons {
            if !icons.is_array() {
                return invalid("Invalid MCP resource icons");
            }
            for icon in icons.items(watch) {
                icon_fields(&icon?, watch)?;
            }
        }
        if meta.as_ref().is_some_and(|meta| !meta.is_object()) {
            return invalid("Invalid MCP field type: _meta");
        }
        Ok(Self {
            server: server.to_owned(),
            uri,
            name: required_text(name, "name")?,
            title: optional_text(title, "title")?,
            description: optional_text(description, "description")?,
            mime_type: optional_text(mime_type, "mimeType")?,
            size: size
                .map(|size| number(&size, "Invalid MCP field type: size"))
                .transpose()?,
            annotations: Annotations::parse(annotations, watch)?,
            icons,
            meta,
        })
    }

    /// The complete projected row as compact JSON on one line.
    pub(crate) fn write_json(&self, out: &mut impl Write, watch: Watch) -> Result<()> {
        put(out, &format!("{{\"server\":{}", Value::from(self.server.as_str())))?;
        for (key, text) in [
            ("name", Some(&self.name)),
            ("uri", Some(&self.uri)),
            ("title", self.title.as_ref()),
            ("description", self.description.as_ref()),
            ("mimeType", self.mime_type.as_ref()),
        ] {
            if let Some(text) = text {
                put(out, &format!(",\"{key}\":"))?;
                text.write_json(out, watch)?;
            }
        }
        if let Some(size) = &self.size {
            put(out, &format!(",\"size\":{size}"))?;
        }
        if let Some(annotations) = &self.annotations {
            put(out, ",\"annotations\":")?;
            annotations.write_json(out, watch)?;
        }
        if let Some(icons) = &self.icons {
            put(out, ",\"icons\":[")?;
            for (index, icon) in icons.items(watch).enumerate() {
                let mut open = if index == 0 { "{" } else { ",{" };
                let keys = ["src", "mimeType", "sizes", "theme"];
                for (key, field) in keys.iter().zip(icon_fields(&icon?, watch)?) {
                    if let Some(field) = field {
                        put(out, &format!("{open}\"{key}\":"))?;
                        field.write_json(out, watch)?;
                        open = ",";
                    }
                }
                put(out, "}")?;
            }
            put(out, "]")?;
        }
        if let Some(meta) = &self.meta {
            put(out, ",\"_meta\":")?;
            meta.write_json(out, watch)?;
        }
        put(out, "}")
    }
}

/// Collects the projected rows of one server, one JSON object per line.
pub(super) struct RowWriter {
    server: String,
    rows: SpoolWriter,
    count: usize,
}

impl RowWriter {
    pub(super) fn new(server: &str) -> Self {
        Self {
            server: server.to_owned(),
            rows: SpoolWriter::new(),
            count: 0,
        }
    }

    /// After an error the writer may hold half a row and must be dropped.
    pub(super) fn push(&mut self, raw: &Json, watch: Watch) -> Result<()> {
        ResourceRow::parse(&self.server, raw, watch)?.write_json(&mut self.rows, watch)?;
        put(&mut self.rows, "\n")?;
        self.count += 1;
        Ok(())
    }

    pub(super) fn finish(self) -> Result<ServerRows> {
        Ok(ServerRows {
            server: self.server,
            rows: self.rows.finish().map_err(storage_error)?,
            count: self.count,
        })
    }
}

#[derive(Debug)]
pub(super) struct ServerRows {
    server: String,
    rows: Spool,
    count: usize,
}

/// What completion needs of one row. Never a substitute for the row, as its texts can be cut or left out.
#[derive(Debug)]
pub(crate) struct ResourceHint {
    pub server: String,
    /// Exact, so it can be inserted and matched. None if it is too long for the index.
    pub uri: Option<String>,
    pub name: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Some text above was cut or left out.
    #[cfg(test)]
    pub shortened: bool,
}

impl ResourceHint {
    fn of(row: &ResourceRow) -> Result<Self> {
        #[cfg(test)]
        let shortened = std::cell::Cell::new(false);
        let cut = |text: &JsonText, limit| -> Result<(String, bool)> {
            let (text, complete) = text.prefix(limit)?;
            #[cfg(test)]
            shortened.set(shortened.get() || !complete);
            Ok((text, complete))
        };
        let (uri, exact) = cut(&row.uri, INDEX_URI)?;
        let name = cut(&row.name, INDEX_TEXT)?.0;
        let short = |text: &Option<JsonText>| -> Result<Option<String>> {
            text.as_ref().map(|text| Ok(cut(text, INDEX_TEXT)?.0)).transpose()
        };
        let (title, description) = (short(&row.title)?, short(&row.description)?);
        Ok(Self {
            server: row.server.clone(),
            uri: exact.then_some(uri),
            name,
            title,
            description,
            #[cfg(test)]
            shortened: shortened.get(),
        })
    }

    fn cost(&self) -> usize {
        let texts = [&self.uri, &self.title, &self.description];
        let texts: usize = texts.into_iter().flatten().map(String::len).sum();
        std::mem::size_of::<Self>() + self.server.len() + self.name.len() + texts
    }
}

#[derive(Debug)]
pub(crate) struct ResourceIndex {
    pub hints: Vec<ResourceHint>,
    /// Rows behind the size limit of the index. They are still in the list and can be read by URI.
    pub omitted: usize,
}

/// Complete rows of all servers that succeeded, in server order. Nothing here is a prefix of a failed list.
#[derive(Debug)]
pub(crate) struct ResourceRows(pub(super) Vec<ServerRows>);

impl ResourceRows {
    pub(crate) fn len(&self) -> usize {
        self.0.iter().map(|server| server.count).sum()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every row in full, one at a time.
    pub(crate) fn iter<'a>(&'a self, watch: Watch<'a>) -> impl Iterator<Item = Result<ResourceRow>> + 'a {
        self.0.iter().flat_map(move |server| {
            Items::lines(&server.rows, watch).map(move |row| ResourceRow::parse(&server.server, &row?, watch))
        })
    }

    /// A small copy for completion that can outlive the list. Independent of what is shown or saved.
    pub(crate) fn index(&self, watch: Watch) -> Result<ResourceIndex> {
        let (mut hints, mut size) = (Vec::new(), 0);
        for row in self.iter(watch) {
            let hint = ResourceHint::of(&row?)?;
            size += hint.cost();
            if size > INDEX_BYTES {
                break;
            }
            hints.push(hint);
        }
        let omitted = self.len() - hints.len();
        Ok(ResourceIndex { hints, omitted })
    }

    /// Length of `json` as a JavaScript string: every line end counts for its comma or the closing bracket.
    pub(crate) fn utf16_units(&self) -> u64 {
        let rows: u64 = self.0.iter().map(|server| server.rows.utf16_units()).sum();
        rows.max(1) + 1
    }

    /// The complete list as one JSON array, for `resource_store::save_text_stream`.
    pub(crate) fn json(&self) -> RowsJson {
        let mut spools: Vec<_> = self.0.iter().map(|server| server.rows.reader()).collect();
        spools.reverse();
        RowsJson {
            spools,
            left: self.len(),
            open: if self.is_empty() { b"[]" } else { b"[" },
        }
    }
}

pub(crate) struct RowsJson {
    /// The next one is last.
    spools: Vec<SpoolReader>,
    left: usize,
    /// Not emitted yet.
    open: &'static [u8],
}

impl Read for RowsJson {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if !self.open.is_empty() {
            return self.open.read(buffer);
        }
        while let Some(spool) = self.spools.last_mut() {
            let count = spool.read(buffer)?;
            if count == 0 {
                self.spools.pop();
                continue;
            }
            // Compact JSON has no other line ends.
            for byte in buffer[..count].iter_mut().filter(|byte| **byte == b'\n') {
                self.left -= 1;
                *byte = if self.left == 0 { b']' } else { b',' };
            }
            return Ok(count);
        }
        Ok(0)
    }
}
