//! OpenClaude @ 2fb88b8: services/compact/snipCompact.ts, utils/messages/apiTransform.ts,
//! tools/SnipTool. A session owns its queue. Never rewrite the on-disk conversation.
use super::*;
use std::collections::{HashMap, HashSet};

pub(crate) fn schema() -> Value {
    json!({"name":"snip","description":"Queue clearly stale tool interactions for removal from active context, not disk. Use raw system-generated snip_id values only; never mention these in replies. Preserve current work. Mixed turns and incomplete parallel results may be kept.","input_schema":{"type":"object","properties":{"message_ids":{"type":"array","items":{"type":"string"},"maxItems":256}},"required":["message_ids"],"additionalProperties":false}})
}

pub(crate) enum RemovedImages {
    Prompt,
    Results,
}

struct Entry {
    id: Uuid,
    size: usize,
    tag: Option<String>,
}
#[derive(Default)]
pub(super) struct Snips {
    entries: Vec<Entry>,
    seen: HashSet<Uuid>,
    pending: HashSet<Uuid>,
}

fn short(id: Uuid) -> String {
    let mut n = (id.as_u128() >> 88) as u64;
    let mut digits = Vec::with_capacity(8);
    loop {
        digits.push(char::from_digit((n % 36) as u32, 36).unwrap());
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.into_iter().rev().take(6).collect()
}
fn normalize(text: &str) -> String {
    let text = text.trim().to_ascii_lowercase();
    if let Some((_, tail)) = text.split_once("snip_id=") {
        return tail.chars().take_while(char::is_ascii_alphanumeric).collect();
    }
    text.strip_prefix("[id:")
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(&text)
        .to_owned()
}
fn blocks(message: &Value) -> &[Value] {
    message["content"].as_array().map_or(&[], Vec::as_slice)
}
impl Snips {
    pub(super) fn record(&mut self, id: &str, message: &Value, size: usize) -> Result<(), String> {
        let id = Uuid::parse_str(id).map_err(|_| "Invalid agent message UUID")?;
        // Unlike general upstream snipping, keep actual user instructions and
        // summaries out of the removal set even when a short id is guessed.
        let tag = (message["role"] == "user" && blocks(message).iter().any(|b| b["type"] == "tool_result"))
            .then(|| short(id));
        if !self.seen.insert(id) {
            return Err("Duplicate active message UUID".into());
        }
        self.entries.push(Entry { id, size, tag });
        Ok(())
    }
}
impl History {
    pub fn tag_results(&self, body: &mut Value) {
        for (message, entry) in body["messages"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .zip(&self.snips.entries)
        {
            let Some(tag) = &entry.tag else { continue };
            if let Some(content) = message["content"].as_array_mut() {
                content.push(json!({"type":"text","text":format!("<system-reminder>snip_id={tag}; system-generated; for snip tool use only; do not discuss in thinking or responses.</system-reminder>")}));
            }
        }
    }
    pub fn queue_snip(&mut self, input: &Value) -> Result<String, String> {
        let ids = input["message_ids"]
            .as_array()
            .filter(|v| v.len() <= 256)
            .ok_or("Expected up to 256 message IDs")?;
        let mut lookup = HashMap::new();
        for entry in &self.snips.entries {
            if let Some(tag) = &entry.tag {
                lookup
                    .entry(tag.as_str())
                    .and_modify(|id| *id = None)
                    .or_insert(Some(entry.id));
            }
        }
        let mut matched = HashSet::new();
        for raw in ids {
            let id = normalize(raw.as_str().ok_or("Expected short message ID string")?);
            if let Some(Some(uuid)) = lookup.get(id.as_str()) {
                matched.insert(*uuid);
            }
        }
        let count = matched.len();
        self.snips.pending.extend(matched);
        Ok(format!("Queued {count} message(s) for snipping before the next model call. Some may be kept if removing them would split a tool call from its result; when pruning old tool output, queue the whole related tool interaction."))
    }

    // Only whole, adjacent, unambiguous interactions. Imported results may
    // span several user rows. Never infer permission to discard assistant text.
    fn paired(&self, requested: &HashSet<Uuid>) -> Vec<Uuid> {
        let mut removed = Vec::new();
        for (i, message) in self.messages.iter().enumerate() {
            let calls = blocks(message);
            if message["role"] != "assistant" || calls.is_empty() || calls.iter().any(|b| b["type"] != "tool_use") {
                continue;
            }
            let mut ids: HashSet<_> = calls.iter().filter_map(|b| b["id"].as_str()).collect();
            if ids.len() != calls.len() {
                continue;
            }
            for j in i + 1..self.messages.len() {
                let results = blocks(&self.messages[j]);
                let entry = &self.snips.entries[j];
                if entry.tag.is_none()
                    || !requested.contains(&entry.id)
                    || !results.iter().all(|b| match b["type"].as_str() {
                        Some("tool_result") => b["tool_use_id"].as_str().is_some_and(|id| ids.remove(id)),
                        Some("image") => true,
                        _ => false,
                    })
                {
                    break;
                }
                if ids.is_empty() {
                    removed.extend(self.snips.entries[i..=j].iter().map(|e| e.id));
                    break;
                }
            }
        }
        removed
    }
    pub fn apply_snips(&mut self, provider: &str) -> Result<bool, String> {
        let pending = std::mem::take(&mut self.snips.pending);
        if pending.is_empty() {
            return Ok(false);
        }
        let removed = self.paired(&pending);
        if removed.is_empty() {
            return Ok(false);
        }
        let ids: Vec<_> = removed.iter().map(Uuid::to_string).collect();
        self.append(provider, json!({"removedUuids":ids}), "snip_boundary")?;
        Ok(true)
    }
    // A provider rejection is not a model snip. Bind it exclusively to the last
    // image-bearing user row. Keep tool results (including side effects) paired.
    fn rejected_tail(&self) -> Option<Uuid> {
        let last = self.messages.last()?;
        (last["role"] == "user" && blocks(last).iter().any(|b| b["type"] == "image"))
            .then(|| self.snips.entries.last().unwrap().id)
    }
    pub(crate) fn reject_images(&mut self, provider: &str) -> Result<Option<RemovedImages>, String> {
        let Some(id) = self.rejected_tail() else {
            return Ok(None);
        };
        let removed = if self.snips.entries.last().unwrap().tag.is_some() {
            RemovedImages::Results
        } else {
            RemovedImages::Prompt
        };
        self.append(
            provider,
            json!({"rejectedImageMessage":id.to_string()}),
            "snip_boundary",
        )?;
        Ok(Some(removed))
    }
    pub(super) fn project_snips(&mut self, metadata: &Value) -> Result<(), String> {
        if let Some(raw) = metadata.get("rejectedImageMessage") {
            let id = Uuid::parse_str(raw.as_str().ok_or("Invalid rejected image ID")?).map_err(err)?;
            if self.rejected_tail() != Some(id) || metadata.get("removedUuids").is_some() {
                return Err("Rejected image boundary does not match the latest message".into());
            }
            let last = self.messages.last_mut().unwrap();
            if blocks(last).iter().any(|b| b["type"] == "tool_result") {
                let content = last["content"].as_array_mut().unwrap();
                content.retain(|b| b["type"] != "image");
                content.push(json!({"type":"text","text":"Images omitted after provider rejection. Tool results remain valid; do not repeat actions."}));
                self.snips.entries.last_mut().unwrap().size = last.to_string().len();
            } else {
                self.messages.pop();
                self.snips.entries.pop();
                self.snips.seen.remove(&id);
            }
            self.recount();
            return Ok(());
        }
        let raw = metadata["removedUuids"]
            .as_array()
            .filter(|ids| !ids.is_empty() && ids.len() <= self.messages.len())
            .ok_or("Invalid snip boundary")?;
        let mut removed = HashSet::new();
        for value in raw {
            removed.insert(Uuid::parse_str(value.as_str().ok_or("Invalid snip UUID")?).map_err(err)?);
        }
        let paired = self.paired(&removed);
        if raw.len() != removed.len() || paired.len() != removed.len() || paired.iter().any(|id| !removed.contains(id))
        {
            return Err("Snip boundary does not identify whole tool interactions".into());
        }
        let mut entries = self.snips.entries.iter();
        self.messages.retain(|_| !removed.contains(&entries.next().unwrap().id));
        self.snips.entries.retain(|e| !removed.contains(&e.id));
        self.snips.seen.retain(|id| !removed.contains(id));
        self.recount();
        Ok(())
    }
    fn recount(&mut self) {
        self.input_tokens = None;
        self.bytes = 0;
        self.budget = ContextBudget::default();
        for (m, entry) in self.messages.iter().zip(&self.snips.entries) {
            self.bytes += entry.size;
            self.budget.observe(m, entry.size, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snip_preserves_mixed_and_partial_turns_and_replays_whole_pairs_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = root.join(format!("{}.jsonl", Uuid::new_v4()));
        let mut h = History::open(&path, root, "chatgpt", false).unwrap();
        let user = json!({"role":"user","content":"preserve this instruction"});
        h.append("chatgpt", user.clone(), "").unwrap();
        let result = |id| json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"old"}]});
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[{"type":"text","text":"keep"},{"type":"tool_use","id":"a"}]}),
            "",
        )
        .unwrap();
        h.append("chatgpt", result("a"), "").unwrap();
        h.append(
            "chatgpt",
            json!({"role":"assistant","content":[{"type":"tool_use","id":"b"},{"type":"tool_use","id":"c"}]}),
            "",
        )
        .unwrap();
        h.append("chatgpt", result("b"), "").unwrap();
        h.append("chatgpt", result("c"), "").unwrap();
        let mut body = json!({"messages":h.messages});
        h.tag_results(&mut body);
        let tag = |i: usize| body["messages"][i]["content"][1]["text"].as_str().unwrap();
        assert_eq!(body["messages"][0], user);
        assert!(!h.messages[2].to_string().contains("snip_id="));
        let first = json!({"message_ids":[tag(2),tag(4),tag(4),"?",short(h.snips.entries[0].id)]});
        assert!(h.queue_snip(&first).unwrap().starts_with("Queued 2 "));
        let before = std::fs::read(&path).unwrap();
        assert!(!h.apply_snips("chatgpt").unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        h.queue_snip(&json!({"message_ids":[tag(4),format!("[id:{}]",normalize(tag(5)))]}))
            .unwrap();
        assert!(h.apply_snips("chatgpt").unwrap());
        assert_eq!(h.messages.len(), 3);
        assert!(std::fs::read(&path).unwrap().starts_with(&before));
        let (messages, bytes) = (h.messages.clone(), h.bytes);
        drop(h);
        let resumed = History::open(&path, root, "chatgpt", true).unwrap();
        assert_eq!(resumed.messages, messages);
        assert_eq!(resumed.bytes, bytes);
        assert_eq!(resumed.messages[0], user);
    }
}
