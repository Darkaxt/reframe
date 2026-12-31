//! OpenClaude ToolSearchTool.ts and prompt.ts @ 2fb88b8, scoped to approved stdio MCP tools.
use super::*;
use crate::permissions::{Decision, Policy};
use std::collections::HashSet;

pub(crate) fn lsp_paths(root: &Path, scope: &str, cancel: &AtomicBool) -> Result<Vec<String>> {
    list(
        root,
        (!scope.is_empty()).then_some(scope).as_slice(),
        false,
        cancel,
        Instant::now() + Duration::from_secs(5),
    )
}

pub(crate) fn lsp_visible(root: &Path, candidates: &HashSet<String>, cancel: &AtomicBool) -> Result<HashSet<String>> {
    let until = Instant::now() + Duration::from_secs(5);
    let mut visible = HashSet::new();
    let mut batch = Vec::new();
    let mut size = 0;
    for file in candidates {
        let len = file.encode_utf16().count() + 3;
        if len > 30000 {
            continue;
        }
        if size + len > 30000 {
            visible.extend(list(root, &batch, true, cancel, until)?);
            batch.clear();
            size = 0;
        }
        batch.push(file.as_str());
        size += len;
    }
    if !batch.is_empty() {
        visible.extend(list(root, &batch, true, cancel, until)?);
    }
    Ok(visible.into_iter().map(|p| p.to_lowercase()).collect())
}
fn list(root: &Path, paths: &[&str], untracked: bool, cancel: &AtomicBool, until: Instant) -> Result<Vec<String>> {
    let root = root_path(root)?;
    let git = root.find("git")?;
    let mut cmd = command(&root, drive_path(&git).unwrap_or(&git))?;
    cmd.args(["-c", "core.fsmonitor=false", "--literal-pathspecs", "ls-files", "-z"]);
    if untracked {
        cmd.args(["--cached", "--others", "--exclude-standard"]);
    }
    cmd.arg("--").args(paths);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let (paths, _) = run_bounded(cmd, None, until, cancel, 2 * 1024 * 1024)?;
    Ok(paths.split_terminator('\0').map(str::to_owned).collect())
}

fn matches<'a>(input: &Value, tools: &[&'a Value]) -> Result<Vec<&'a Value>> {
    let query = input["query"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 1024)
        .ok_or("Expected a nonempty search query up to 1024 bytes")?
        .to_lowercase();
    let limit = input
        .get("max_results")
        .map_or(Some(5), Value::as_u64)
        .filter(|n| (1..=128).contains(n))
        .ok_or("Expected max_results from 1 to 128")? as usize;
    let name = |tool: &'a Value| tool["name"].as_str().unwrap_or_default();
    if let Some(requested) = query.strip_prefix("select:") {
        let mut seen = HashSet::new();
        return Ok(requested
            .split(',')
            .map(str::trim)
            .filter(|s| seen.insert(*s))
            .filter_map(|s| tools.iter().copied().find(|t| name(t).eq_ignore_ascii_case(s)))
            .collect());
    }
    if let Some(tool) = tools.iter().copied().find(|t| name(t).eq_ignore_ascii_case(&query)) {
        return Ok(vec![tool]);
    }
    if query.starts_with("mcp__") && query.len() > 5 {
        let prefix: Vec<_> = tools
            .iter()
            .copied()
            .filter(|t| name(t).to_ascii_lowercase().starts_with(&query))
            .take(limit)
            .collect();
        if !prefix.is_empty() {
            return Ok(prefix);
        }
    }
    let terms: Vec<_> = query
        .split_whitespace()
        .map(|s| match s.strip_prefix('+') {
            Some(term) if !term.is_empty() => (true, term),
            _ => (false, s),
        })
        .collect();
    if terms.len() > 32 {
        return Err("Too many search terms".into());
    }
    let patterns = terms
        .iter()
        .map(|(_, term)| regex::Regex::new(&format!(r"\b{}\b", regex::escape(term))).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>>>()?;
    let mut ranked = Vec::new();
    'candidate: for &tool in tools {
        let lower = name(tool).trim_start_matches("mcp__").to_ascii_lowercase();
        let parts: Vec<_> = lower.split('_').filter(|s| !s.is_empty()).collect();
        let description = tool["description"].as_str().unwrap_or_default().to_lowercase();
        let mut score = 0;
        for (&(required, term), pattern) in terms.iter().zip(&patterns) {
            let points = if parts.contains(&term) {
                12
            } else if parts.iter().any(|p| p.contains(term)) {
                6
            } else {
                0
            };
            let desc = pattern.is_match(&description);
            if required && points == 0 && !desc {
                continue 'candidate;
            }
            score += points + if desc { 2 } else { 0 };
        }
        if score > 0 {
            ranked.push((score, tool));
        }
    }
    ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Ok(ranked.into_iter().take(limit).map(|(_, t)| t).collect())
}

pub(crate) const RESOURCE_TOOLS: [&str; 3] = [
    "ListMcpResourcesTool",
    "ListMcpResourceTemplatesTool",
    "ReadMcpResourceTool",
];

pub(crate) fn is_resource_tool(name: &str) -> bool {
    RESOURCE_TOOLS.contains(&name)
}

fn resource_schemas() -> &'static [Value; 3] {
    static SCHEMAS: std::sync::OnceLock<[Value; 3]> = std::sync::OnceLock::new();
    SCHEMAS.get_or_init(resources::schemas)
}

impl Extensions {
    pub fn set_web_search(&mut self, schema: Option<Value>) {
        self.web_search = schema;
    }
    /// The helpers with at least one connected and permitted server. Each caller narrows them further.
    pub(crate) fn resource_helpers(&self, policy: &Policy) -> Vec<&'static Value> {
        let offered = |schema: &&Value| {
            schema["name"]
                .as_str()
                .is_some_and(|name| self.has_live_resource_server_for(policy, name))
        };
        resource_schemas().iter().filter(offered).collect()
    }
    pub(super) fn clear_resource_selection(&mut self) -> bool {
        let before = self.selected.len();
        self.selected.retain(|name| !is_resource_tool(name));
        self.selected.len() != before
    }
    pub(super) fn prune_stale_resource_selection(&mut self) -> bool {
        if self.has_live_resource_server() {
            return false;
        }
        self.clear_resource_selection()
    }
    fn searchable(&self, policy: &Policy) -> Vec<&Value> {
        self.tools
            .iter()
            .filter(|t| self.servers[t.server].as_ref().is_some_and(|s| !s.dirty))
            .map(|t| &t.schema)
            .chain(self.resource_helpers(policy))
            .chain(self.web_search.iter())
            .chain(self.lsp.iter())
            .chain(self.interactions.iter())
            .filter(|schema| policy.decide(schema["name"].as_str().unwrap_or_default(), &json!({})) != Decision::Deny)
            .collect()
    }
    pub fn available(&self, policy: &Policy) -> Vec<Value> {
        let candidates = self.searchable(policy);
        if policy.decide("ToolSearch", &json!({})) == Decision::Deny {
            return candidates.into_iter().cloned().collect();
        }
        let always: HashSet<_> = self
            .tools
            .iter()
            .filter(|t| t.always)
            .filter_map(|t| t.schema["name"].as_str())
            .collect();
        let has_candidates = !candidates.is_empty();
        let mut tools = Vec::new();
        let mut deferred = Vec::new();
        for tool in candidates {
            let name = tool["name"].as_str().unwrap_or_default();
            if always.contains(name) || self.selected.contains(name) {
                tools.push(tool.clone());
            } else if name == "AskUserQuestion" {
                deferred.push("AskUserQuestion (ask the user a multiple-choice or custom question)");
            } else if name == "EnterPlanMode" {
                deferred.push("EnterPlanMode (design an approach before coding)");
            } else if name == "ExitPlanMode" {
                deferred.push("ExitPlanMode (present a saved plan for approval)");
            } else if name == "EnterWorktree" {
                deferred.push("EnterWorktree (create an isolated git worktree and switch into it)");
            } else if name == "ExitWorktree" {
                deferred.push("ExitWorktree (exit a worktree session and return to the original directory)");
            } else if name == "LSP" {
                deferred.push("LSP (code definitions, references, symbols and hover)");
            } else if name == "WebSearch" {
                deferred.push("WebSearch (search the web for current information)");
            } else if name == "ListMcpResourcesTool" {
                deferred.push("ListMcpResourcesTool (list resources on connected MCP servers)");
            } else if name == "ListMcpResourceTemplatesTool" {
                deferred.push("ListMcpResourceTemplatesTool (list MCP resource URI templates)");
            } else if name == "ReadMcpResourceTool" {
                deferred.push("ReadMcpResourceTool (read an MCP resource by server and URI)");
            } else {
                deferred.push(name);
            }
        }
        if self.pending.is_some() || has_candidates {
            if self.pending.is_some() {
                deferred.push("Approved MCP servers are connecting. Search to await discovery.");
            }
            let names = deferred.join(", ");
            tools.push(json!({"name":"ToolSearch","description":format!("Load deferred tool schemas for the next request. Use select:name1,name2, keywords, or +required terms. Deferred tools: {names}"),"input_schema":{"type":"object","properties":{"query":{"type":"string"},"max_results":{"type":"integer","minimum":1,"maximum":128,"description":"Default 5"}},"required":["query"],"additionalProperties":false}}));
        }
        tools
    }
    pub fn search(&mut self, policy: &Policy, input: &Value, cancel: &AtomicBool) -> Result<String> {
        self.finish_discovery(true, cancel)?;
        let tools = self.searchable(policy);
        let found = matches(input, &tools)?;
        if found.is_empty() {
            return Ok("No matching deferred tools found".into());
        }
        let mut out = String::from("<functions>\n");
        let mut names = Vec::new();
        for schema in found {
            let line =
                json!({"name":schema["name"],"description":schema["description"],"parameters":schema["input_schema"]})
                    .to_string()
                    .replace('<', "\\u003c");
            if out.len() + line.len() + 50 > INPUT {
                return Err("Matched schemas exceed 64 KiB; narrow the search".into());
            }
            out.push_str(&format!("<function>{line}</function>\n"));
            names.push(schema["name"].as_str().unwrap().to_owned());
        }
        out.push_str("</functions>");
        self.selected.extend(names);
        self.updated = true;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_interviews_explain_their_purpose() {
        let ext = Extensions {
            interactions: ["AskUserQuestion", "EnterPlanMode", "ExitPlanMode"]
                .map(|name| json!({"name":name}))
                .to_vec(),
            ..Default::default()
        };
        let policy = Policy::parse(&json!({})).unwrap();
        let tools = ext.available(&policy);
        let hint = tools[0]["description"].as_str().unwrap();
        for purpose in ["custom question", "before coding", "saved plan"] {
            assert!(hint.contains(purpose), "{hint}");
        }
    }
    #[test]
    fn web_search_discovery_does_not_require_mcp() {
        let mut ext = Extensions::default();
        let policy = Policy::parse(&json!({})).unwrap();
        let eager = Policy::parse(&json!({"permissions":{"deny":["ToolSearch"]}})).unwrap();
        ext.set_web_search(Some(json!({"name":"WebSearch","description":"Search the web"})));
        assert_eq!(ext.available(&policy)[0]["name"], "ToolSearch");
        assert_eq!(ext.available(&eager)[0]["name"], "WebSearch");
        let found = ext
            .search(&policy, &json!({"query":"select:WebSearch"}), &AtomicBool::new(false))
            .unwrap();
        assert!(found.contains("WebSearch"));
        assert_eq!(ext.available(&policy)[0]["name"], "WebSearch");
        ext.set_web_search(None);
        assert!(ext.available(&policy).is_empty());
    }

    #[test]
    fn approved_discovery_search_and_policy_are_bound_to_the_current_generation() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let config = json!({"mcpServers":{"fixture":{"command":"pwsh","args":["-NoProfile","-NonInteractive","-Command",include_str!("../../tests/discovery.ps1")]}}});
        let mut ext = Extensions::begin(dir.path(), &config, &cancel).unwrap();
        let policy = Policy::parse(&json!({"permissions":{"deny":["mcp__fixture__second"]}})).unwrap();
        assert_eq!(ext.available(&policy)[0]["name"], "ToolSearch");
        let found = ext
            .search(&policy, &json!({"query":"+fixture before"}), &cancel)
            .unwrap();
        assert!(found.contains("mcp__fixture__before"));
        assert!(ext.refresh(&cancel).unwrap());
        assert_eq!(ext.available(&policy)[0]["name"], "mcp__fixture__before");
        ext.call_tool("mcp__fixture__before", &json!({}), &cancel).unwrap();
        assert_eq!(
            ext.search(&policy, &json!({"query":"before"}), &cancel).unwrap(),
            "No matching deferred tools found"
        );
        assert!(ext.refresh(&cancel).unwrap());
        let tools = ext.available(&policy);
        assert_eq!(tools.len(), 1);
        assert!(!tools[0].to_string().contains("second"));
        let selection = ext
            .search(
                &policy,
                &json!({"query":"select:mcp__fixture__second,mcp__fixture__after"}),
                &cancel,
            )
            .unwrap();
        assert!(!selection.contains("second"));
        assert!(selection.contains("mcp__fixture__after"));
    }
}
