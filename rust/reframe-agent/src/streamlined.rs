//! Recovery console message output, adapted from OpenClaude 2fb88b8 src/utils/streamlinedTransform.ts.
use serde_json::{json, Value};
#[derive(Default)]
pub(super) struct Counts([usize; 5]);
impl Counts {
    pub fn transform(&mut self, message: &Value) -> Option<Value> {
        let mut text = Vec::new();
        for block in message["content"].as_array()? {
            match block["type"].as_str() {
                Some("text") => text.push(block["text"].as_str()?),
                Some("tool_use") => {
                    let name = block["name"].as_str()?;
                    let groups: &[&[&str]] = &[
                        &["LSP", "Grep", "Glob", "WebSearch"],
                        &["Read", "ListMcpResources"],
                        &["Write", "Edit", "NotebookEdit"],
                        &["Bash", "Exec", "PowerShell", "TaskStop", "Tmux"],
                    ];
                    let index = groups
                        .iter()
                        .position(|g| g.iter().any(|p| name.starts_with(p)))
                        .unwrap_or(4);
                    self.0[index] += 1;
                }
                _ => {}
            }
        }
        let joined = text.join("\n");
        if !joined.trim().is_empty() {
            self.0.fill(0);
            return Some(json!({"type":"streamlined_text","text":joined.trim()}));
        }
        let mut phrases = Vec::new();
        for (n, (verb, noun)) in self.0.into_iter().zip([
            ("searched ", "pattern"),
            ("read ", "file"),
            ("wrote ", "file"),
            ("ran ", "command"),
            ("", "other tool"),
        ]) {
            if n > 0 {
                phrases.push(format!("{verb}{n} {noun}{}", if n == 1 { "" } else { "s" }));
            }
        }
        let mut summary = phrases.join(", ");
        summary.get_mut(..1)?.make_ascii_uppercase();
        Some(json!({"type":"streamlined_tool_use_summary","tool_summary":summary}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn language_search_accumulates_until_text() {
        let mut counts = Counts::default();
        let search = json!({"content":[{"type":"tool_use","name":"LSP"}]});
        assert_eq!(counts.transform(&search).unwrap()["tool_summary"], "Searched 1 pattern");
        assert_eq!(
            counts.transform(&search).unwrap()["tool_summary"],
            "Searched 2 patterns"
        );
        assert_eq!(
            counts
                .transform(&json!({"content":[{"type":"text","text":"ok"}]}))
                .unwrap()["text"],
            "ok"
        );
        assert_eq!(counts.transform(&search).unwrap()["tool_summary"], "Searched 1 pattern");
    }
}
