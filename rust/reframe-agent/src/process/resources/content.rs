//! The contents of a resource reply, of any total size.
use super::super::frame::json::{Json, JsonBlob, JsonText, Watch};
use super::RpcError;

type Result<T> = std::result::Result<T, RpcError>;

#[derive(Debug)]
pub(crate) enum ResourceContentBody {
    Text(JsonText),
    Blob(JsonBlob),
}

#[derive(Debug)]
pub(crate) struct ResourceContent {
    pub uri: JsonText,
    /// `prefix` is enough to choose a file type, as parameters come last.
    pub mime_type: Option<JsonText>,
    pub body: ResourceContentBody,
}

pub(crate) fn required_text(field: Option<Json>, key: &str) -> Result<JsonText> {
    field
        .and_then(|field| field.text())
        .ok_or_else(|| RpcError::Invalid(format!("Invalid or missing MCP field: {key}")))
}

/// The protocol has no nullable fields, so an explicit null is as invalid as any other wrong type.
pub(crate) fn optional_text(field: Option<Json>, key: &str) -> Result<Option<JsonText>> {
    field.map(|field| required_text(Some(field), key)).transpose()
}

impl ResourceContent {
    /// Checks everything except the encoding of a blob, see `verify`.
    pub(crate) fn parse(item: &Json, watch: Watch) -> Result<Self> {
        let invalid = |message: &str| Err(RpcError::Invalid(message.into()));
        if !item.is_object() {
            return invalid("Invalid MCP resource content item");
        }
        let [uri, mime_type, text, blob] = item.fields(["uri", "mimeType", "text", "blob"], watch)?;
        let uri = required_text(uri, "uri")?;
        if uri.is_empty() {
            return invalid("Empty MCP field: uri");
        }
        let mime_type = optional_text(mime_type, "mimeType")?;
        let present = |field: Option<Json>| field.filter(|value| !value.is_null());
        let body = match (present(text), present(blob)) {
            (text @ Some(_), None) => ResourceContentBody::Text(required_text(text, "text")?),
            (None, blob @ Some(_)) => ResourceContentBody::Blob(JsonBlob::new(required_text(blob, "blob")?)),
            _ => return invalid("MCP resource content must have exactly one of text or blob"),
        };
        Ok(Self { uri, mime_type, body })
    }

    pub(crate) fn verify(&self, watch: Watch) -> Result<()> {
        match &self.body {
            ResourceContentBody::Text(_) => Ok(()),
            ResourceContentBody::Blob(blob) => blob.verify(watch).map(|_| ()),
        }
    }
}

/// The checked `contents` of one reply. Any number of parts shares the one spool of the reply.
#[derive(Debug)]
pub(crate) struct ResourceContents {
    items: Json,
    count: usize,
}

impl ResourceContents {
    /// Checks every part, blob encoding included, before any of them is handed out.
    pub(super) fn parse(reply: &Json, watch: Watch) -> Result<Self> {
        let [items] = reply.fields(["contents"], watch)?;
        let items = items
            .filter(Json::is_array)
            .ok_or_else(|| RpcError::Invalid("Missing MCP resource contents".into()))?;
        let mut contents = Self { items, count: 0 };
        let mut count = 0;
        for item in contents.iter(watch) {
            item?.verify(watch)?;
            count += 1;
        }
        contents.count = count;
        Ok(contents)
    }

    pub(crate) fn len(&self) -> usize {
        self.count
    }

    pub(crate) fn iter<'a>(&self, watch: Watch<'a>) -> impl Iterator<Item = Result<ResourceContent>> + 'a {
        self.items
            .items(watch)
            .map(move |item| ResourceContent::parse(&item?, watch))
    }
}
