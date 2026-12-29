//! Typed JSON-RPC 2.0 transport helpers for stdio MCP servers.
use super::frame::json::{Json, Watch, ITEM_LIMIT};
use super::frame::Spool;
use super::*;

const ERROR_TEXT: u64 = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RpcError {
    Cancelled,
    Timeout,
    Disconnected(String),
    MalformedFrame(String),
    /// The private temporary file of a message or a result failed.
    Storage(String),
    /// A complete reply whose content breaks the protocol.
    Invalid(String),
    /// A complete reply with metadata too large to hold in memory.
    Oversized(String),
    /// `message` is short, printable server text. The `data` of the error is never kept: it has no agreed content,
    /// and errors reach hooks, logs and the history.
    JsonRpc {
        code: i64,
        message: String,
    },
}

impl RpcError {
    /// The reply was read completely, so the next request can use the same connection.
    pub(super) fn keeps_connection(&self) -> bool {
        matches!(self, Self::Invalid(_) | Self::Oversized(_) | Self::JsonRpc { .. })
    }

    /// OpenClaude 2fb88b8 services/mcp/client.ts:244 uses the same code.
    pub(crate) fn needs_auth(&self) -> bool {
        matches!(self, Self::JsonRpc { code: 401, .. })
    }

    pub(crate) fn into_string(self) -> String {
        if self.needs_auth() {
            return "MCP server requires authorization (401)".into();
        }
        match self {
            Self::Cancelled => "process cancelled".into(),
            Self::Timeout => "process deadline exceeded".into(),
            Self::Disconnected(msg)
            | Self::MalformedFrame(msg)
            | Self::Storage(msg)
            | Self::Invalid(msg)
            | Self::Oversized(msg) => msg,
            Self::JsonRpc { code, message } => format!("MCP error {code}: {message}"),
        }
    }
}

pub(super) fn rpc_checkpoint(cancel: &AtomicBool, until: Instant) -> std::result::Result<(), RpcError> {
    if cancel.load(Ordering::Relaxed) {
        Err(RpcError::Cancelled)
    } else if Instant::now() >= until {
        Err(RpcError::Timeout)
    } else {
        Ok(())
    }
}

/// The checked top level of one message. `result` stays in its spool.
pub(super) struct Envelope {
    pub(super) method: Option<Json>,
    pub(super) id: Option<Value>,
    error: Option<Json>,
    result: Option<Json>,
}

impl Envelope {
    /// Validates the complete message before anything of it is used.
    pub(super) fn parse(frame: &Spool, watch: Watch) -> std::result::Result<Self, RpcError> {
        let keys = ["jsonrpc", "method", "id", "error", "result"];
        let [version, method, id, error, result] = Json::document(frame, keys, watch)?;
        // Protocol fields larger than any request of ours are as invalid as a wrong type.
        let small = |field: Option<Json>| field.and_then(|field| field.value(INPUT as u64).ok());
        if small(version).is_none_or(|version| version != "2.0") {
            return Err(RpcError::MalformedFrame("invalid MCP JSON-RPC version".into()));
        }
        if id.is_some() && small(id.clone()).is_none() {
            return Err(RpcError::MalformedFrame("invalid MCP message ID".into()));
        }
        Ok(Self {
            method,
            id: small(id),
            error,
            result,
        })
    }

    fn into_result(self, id: u64, watch: Watch) -> std::result::Result<Json, RpcError> {
        let malformed = |message: &str| Err(RpcError::MalformedFrame(message.into()));
        if self.id.as_ref().and_then(Value::as_u64) != Some(id) {
            return malformed("unexpected MCP response ID");
        }
        let Some(error) = self.error else {
            return self
                .result
                .ok_or_else(|| RpcError::MalformedFrame("missing MCP result".into()));
        };
        if self.result.is_some() {
            return malformed("MCP response contained both result and error");
        }
        if !error.is_object() {
            return malformed("malformed MCP JSON-RPC error");
        }
        let [code, message] = error.fields(["code", "message"], watch)?;
        let code = code.and_then(|code| code.value(ITEM_LIMIT).ok()?.as_i64());
        let Some(code) = code else {
            return malformed("malformed MCP JSON-RPC error code");
        };
        let Some(message) = message.and_then(|message| message.text()) else {
            return malformed("malformed MCP JSON-RPC error message");
        };
        let (message, complete) = message.prefix(ERROR_TEXT)?;
        let unsafe_char = |c: char| c.is_control() || crate::unsafe_plan_char(c);
        let mut message = message.replace(unsafe_char, " ");
        if !complete {
            message.push_str(" [shortened]");
        }
        Err(RpcError::JsonRpc { code, message })
    }
}

impl Server {
    pub(super) fn send(&self, frame: &Value, until: Instant, cancel: &AtomicBool) -> Result<()> {
        self.send_rpc(frame, until, cancel).map_err(RpcError::into_string)
    }

    pub(super) fn send_rpc(
        &self,
        frame: &Value,
        until: Instant,
        cancel: &AtomicBool,
    ) -> std::result::Result<(), RpcError> {
        let mut bytes = message_bytes(frame).map_err(RpcError::MalformedFrame)?;
        bytes.push(b'\n');
        loop {
            rpc_checkpoint(cancel, until)?;
            match self.writer.try_send(bytes) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(returned)) => bytes = returned,
                Err(TrySendError::Disconnected(_)) => {
                    return Err(RpcError::Disconnected("MCP stdin closed".into()));
                }
            }
            thread::sleep(TICK);
        }
    }

    /// Returns the validated result. It stays on disk if it is large, for the typed readers in `frame`.
    pub(super) fn request_rpc(
        &mut self,
        method: &str,
        params: Value,
        until: Instant,
        cancel: &AtomicBool,
    ) -> std::result::Result<Json, RpcError> {
        self.id = self
            .id
            .checked_add(1)
            .ok_or_else(|| RpcError::MalformedFrame("MCP request ID overflow".into()))?;
        let id = self.id;
        self.send_rpc(
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            until,
            cancel,
        )?;
        let watch = Watch {
            cancel,
            until: Some(until),
        };
        loop {
            rpc_checkpoint(cancel, until)?;
            if let Ok(error) = self.write_errors.try_recv() {
                return Err(RpcError::Disconnected(format!("MCP stdin write failed: {error}")));
            }
            let frame = match self.frames.recv_timeout(TICK) {
                Ok(frame) => frame?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(RpcError::Disconnected("MCP stdout closed".into()));
                }
            };
            let message = Envelope::parse(&frame, watch)?;
            if message.method.is_some() {
                self.notification_rpc(message, until, cancel)?;
                continue;
            }
            return message.into_result(id, watch);
        }
    }
}
