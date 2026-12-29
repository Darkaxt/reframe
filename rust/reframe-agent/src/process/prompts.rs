//! `prompts/get` on an approved live connection. OpenClaude 2fb88b8 src/services/mcp/client.ts.
use super::frame::json::Watch;
use super::frame::reply::PromptReply;
use super::*;
use std::collections::BTreeMap;

const METHOD: &str = "prompts/get";

impl Extensions {
    /// Whether a connected server offers prompts. `None` when no server of that name is connected.
    pub(crate) fn offers_prompts(&self, server: &str) -> Option<bool> {
        let mut live = self.servers.iter().flatten();
        live.find(|live| live.name == server).map(|live| live.prompts)
    }

    /// Asks once and returns the validated reply. Never starts or reconnects a server. The caller has already
    /// checked that this server may be used.
    pub(crate) fn get_prompt(
        &mut self,
        server: &str,
        name: &str,
        arguments: &BTreeMap<String, String>,
        cancel: &AtomicBool,
    ) -> std::result::Result<PromptReply, CallError> {
        if name.is_empty() {
            return Err("Expected an MCP prompt name".into());
        }
        let until = Instant::now() + RPC_TIMEOUT;
        // Before the connection is touched, so that it survives.
        checkpoint(cancel, until)?;
        let params = json!({"name":name,"arguments":arguments});
        // An oversized request would otherwise look like a broken transport.
        message_bytes(&json!({"jsonrpc":"2.0","id":u64::MAX,"method":METHOD,"params":params}))
            .map_err(|_| "MCP prompt arguments are too long")?;
        let slot = self
            .servers
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|live| live.name == server))
            .ok_or("MCP server is not connected")?;
        let live = slot.as_mut().ok_or("MCP server is not connected")?;
        if !live.prompts {
            return Err("MCP server does not support prompts".into());
        }
        if let Err(error) = live.drain(until, cancel) {
            *slot = None;
            return Err(error.into());
        }
        let watch = Watch {
            cancel,
            until: Some(until),
        };
        let reply = live
            .request_rpc(METHOD, params, until, cancel)
            .and_then(|result| PromptReply::parse(&live.name, &result, watch));
        reply.map_err(|error| {
            if !error.keeps_connection() {
                *slot = None;
            }
            CallError::Failed(error)
        })
    }
}

#[cfg(test)]
mod tests;
