//! Checked `tools/call` and `prompts/get` replies, with the content blocks both share. Shapes as OpenClaude 2fb88b8
//! src/services/mcp/client.ts transformResultContent and the MCP SDK schemas behind it.
use super::json::{Json, JsonBlob, JsonText, Watch};
use crate::process::resources::{required_text, ResourceContent, ResourceRow};
use crate::process::rpc::RpcError;

type Result<T> = std::result::Result<T, RpcError>;

fn invalid<T>(message: &str) -> Result<T> {
    Err(RpcError::Invalid(message.into()))
}

/// One content block. Text and data are readers over the reply, so converting them in order needs no large buffer.
#[derive(Debug)]
pub(crate) enum Block {
    Text(JsonText),
    Image {
        mime_type: JsonText,
        data: JsonBlob,
    },
    Audio {
        mime_type: JsonText,
        data: JsonBlob,
    },
    Resource(ResourceContent),
    /// Only shown. The client never fetches it by itself.
    Link(Box<ResourceRow>),
}

impl Block {
    fn parse(item: &Json, server: &str, watch: Watch) -> Result<Self> {
        let [kind, text, data, mime_type, resource] =
            item.fields(["type", "text", "data", "mimeType", "resource"], watch)?;
        let kind = required_text(kind, "type")?.within(64);
        match kind.as_deref() {
            Ok("text") => Ok(Self::Text(required_text(text, "text")?)),
            Ok(kind @ ("image" | "audio")) => {
                let data = JsonBlob::new(required_text(data, "data")?);
                let mime_type = required_text(mime_type, "mimeType")?;
                Ok(if kind == "image" {
                    Self::Image { mime_type, data }
                } else {
                    Self::Audio { mime_type, data }
                })
            }
            Ok("resource") => match resource {
                Some(resource) => ResourceContent::parse(&resource, watch).map(Self::Resource),
                None => invalid("Missing MCP embedded resource"),
            },
            Ok("resource_link") => {
                let link = ResourceRow::parse(server, item, watch)?;
                Ok(Self::Link(Box::new(link)))
            }
            _ => invalid("Unknown MCP content type"),
        }
    }

    fn verify(&self, watch: Watch) -> Result<()> {
        match self {
            Self::Image { data, .. } | Self::Audio { data, .. } => data.verify(watch).map(|_| ()),
            Self::Resource(content) => content.verify(watch),
            Self::Text(_) | Self::Link(_) => Ok(()),
        }
    }
}

/// A complete, valid reply. Dropping it and everything taken from it removes its temporary file.
#[derive(Debug)]
pub(crate) struct ToolReply {
    /// The connection that answered, never a label from the reply.
    pub server: String,
    pub is_error: bool,
    /// In this order the first one present is the result: `toolResult`, `structuredContent`, then the blocks.
    /// The first two can have any size: stream them with `Json::write_json` or `Json::reader`.
    pub legacy: Option<Json>,
    pub structured: Option<Json>,
    content: Option<Json>,
    raw: Json,
}

impl ToolReply {
    pub(crate) fn parse(server: &str, raw: Json, watch: Watch) -> Result<Self> {
        if !raw.is_object() {
            return invalid("invalid MCP tool result");
        }
        let [legacy, structured, content, is_error] =
            raw.fields(["toolResult", "structuredContent", "content", "isError"], watch)?;
        if structured.as_ref().is_some_and(|value| !value.is_object()) {
            return invalid("Invalid MCP structured content");
        }
        if content.as_ref().is_some_and(|value| !value.is_array()) {
            return invalid("Invalid MCP tool content");
        }
        let is_error = match is_error.map(|flag| flag.boolean()) {
            None => false,
            Some(Some(flag)) => flag,
            Some(None) => return invalid("Invalid MCP field type: isError"),
        };
        let reply = Self {
            server: server.to_owned(),
            is_error,
            legacy,
            structured,
            content,
            raw,
        };
        for block in reply.blocks(watch) {
            block?.verify(watch)?;
        }
        Ok(reply)
    }

    /// The content blocks in order. Can be repeated, for example to measure before converting.
    pub(crate) fn blocks<'a>(&self, watch: Watch<'a>) -> impl Iterator<Item = Result<Block>> + 'a {
        let server = self.server.clone();
        let items = self.content.as_ref().map(|content| content.items(watch));
        items
            .into_iter()
            .flatten()
            .map(move |item| Block::parse(&item?, &server, watch))
    }

    pub(crate) fn raw(&self) -> &Json {
        &self.raw
    }
}

#[derive(Debug)]
pub(crate) struct PromptMessage {
    pub role: String,
    pub content: Block,
}

/// A complete, valid `prompts/get` reply.
#[derive(Debug)]
pub(crate) struct PromptReply {
    pub server: String,
    messages: Json,
}

impl PromptReply {
    pub(crate) fn parse(server: &str, raw: &Json, watch: Watch) -> Result<Self> {
        let [messages] = raw.fields(["messages"], watch)?;
        let Some(messages) = messages.filter(Json::is_array) else {
            return invalid("Missing MCP prompt messages");
        };
        let reply = Self {
            server: server.to_owned(),
            messages,
        };
        for message in reply.messages(watch) {
            message?.content.verify(watch)?;
        }
        Ok(reply)
    }

    pub(crate) fn messages<'a>(&self, watch: Watch<'a>) -> impl Iterator<Item = Result<PromptMessage>> + 'a {
        let server = self.server.clone();
        self.messages.items(watch).map(move |item| {
            let [role, content] = item?.fields(["role", "content"], watch)?;
            let role = required_text(role, "role")?.within(64)?;
            if !matches!(role.as_str(), "user" | "assistant") {
                return invalid("Invalid MCP prompt role");
            }
            match content {
                Some(content) => Ok(PromptMessage {
                    role,
                    content: Block::parse(&content, &server, watch)?,
                }),
                None => invalid("Missing MCP prompt content"),
            }
        })
    }
}
