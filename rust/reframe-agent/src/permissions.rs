//! Bounded local policy; an Allow is not a substitute for external approval.
//! Rule grammar and ordering adapted from OpenClaude, commit 2fb88b8
//! (`src/utils/permissions/{permissionRuleParser,permissions,permissionSetup}.ts`).

use serde_json::Value;

const MAX_RULES: usize = 1024;
const MAX_RULE_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Deny,
    Ask,
    Allow,
}

#[derive(Debug, Default)]
enum Mode {
    #[default]
    Default,
    Plan,
    DontAsk,
}

#[derive(Debug)]
enum Rule {
    Tool(String),
    McpServer(String),
    Domain(String),
}

#[derive(Debug, Default)]
pub struct Policy {
    deny: Vec<Rule>,
    ask: Vec<Rule>,
    allow: Vec<Rule>,
    mode: Mode,
}

impl Policy {
    pub fn server_denied(&self, name: &str) -> bool {
        self.deny
            .iter()
            .any(|rule| matches!(rule, Rule::McpServer(server) if server == name))
    }

    /// Whether `helper` is permitted for MCP resource `server`: checks the normal
    /// bare decision plus actual deny rules matching `mcp__<server>__<helper>`
    /// (including server-wide `mcp__<server>` / `mcp__<server>__*`).
    /// Rejects invalid names; never grants bare calls from a qualified allow.
    pub(crate) fn resource_server_allowed(&self, server: &str, helper: &str) -> bool {
        if server.is_empty()
            || server.contains("__")
            || !identifier(server)
            || !identifier(helper)
            || self.decide(helper, &serde_json::json!({})) == Decision::Deny
        {
            return false;
        }
        let qualified = format!("mcp__{server}__{helper}");
        if qualified.len() > MAX_RULE_BYTES {
            return false;
        }
        let empty = serde_json::json!({});
        !self.deny.iter().any(|rule| rule.matches(&qualified, &empty))
    }

    pub(crate) fn web_visible(&self) -> bool {
        !matches!(self.mode, Mode::Plan)
            && !self.deny.iter().any(|r| matches!(r,Rule::Tool(t) if t=="WebFetch"))
            && (self.decide("WebFetch", &serde_json::json!({})) != Decision::Deny
                || self.allow.iter().chain(&self.ask).any(|r| matches!(r, Rule::Domain(_))))
    }
    /// The interactive session owns plan restrictions and the durable exit.
    /// Keep the static restriction on unattended paths without a review UI.
    pub fn take_initial_plan(&mut self) -> bool {
        if matches!(self.mode, Mode::Plan) {
            self.mode = Mode::Default;
            true
        } else {
            false
        }
    }
    pub fn mode_name(&self) -> &'static str {
        match self.mode {
            Mode::Default => "default",
            Mode::Plan => "plan",
            Mode::DontAsk => "dontAsk",
        }
    }
    /// Reject the whole configuration on unsupported rules. The caller must
    /// surface this error and stop dispatch, not fall back to an empty policy.
    pub fn parse(settings: &Value) -> Result<Self, String> {
        let settings = settings.as_object().ok_or("settings must be an object")?;
        let Some(permissions) = settings.get("permissions") else {
            return Ok(Self::default());
        };
        let permissions = permissions.as_object().ok_or("permissions must be an object")?;
        let mode = match permissions.get("defaultMode") {
            None => Mode::Default,
            Some(mode) => match mode.as_str() {
                Some("default") => Mode::Default,
                Some("plan") => Mode::Plan,
                Some("dontAsk") => Mode::DontAsk,
                _ => return Err("unsupported permissions.defaultMode".into()),
            },
        };
        let mut remaining = MAX_RULES;
        let mut rules = |key| -> Result<Vec<Rule>, String> {
            let Some(list) = permissions.get(key) else {
                return Ok(Vec::new());
            };
            let list = list
                .as_array()
                .ok_or_else(|| format!("permissions.{key} must be an array"))?;
            remaining = remaining.checked_sub(list.len()).ok_or("too many permission rules")?;
            list.iter()
                .enumerate()
                .map(|(index, rule)| {
                    rule.as_str()
                        .and_then(Rule::parse)
                        .ok_or_else(|| format!("invalid or unsupported permission rule at permissions.{key}[{index}]"))
                })
                .collect()
        };
        Ok(Self {
            deny: rules("deny")?,
            ask: rules("ask")?,
            allow: rules("allow")?,
            mode,
        })
    }

    /// `name` must be the trusted dispatch identifier, including the MCP
    /// namespace for external tools. The dispatcher still validates schemas.
    pub fn explicit_ask(&self, name: &str, input: &Value) -> bool {
        self.ask.iter().any(|rule| rule.matches(canonical_name(name), input))
    }
    pub fn decide(&self, name: &str, input: &Value) -> Decision {
        if !input.is_object() || name.len() > MAX_RULE_BYTES || !identifier(name) {
            return Decision::Deny;
        }
        let name = canonical_name(name);
        let matches = |rules: &[Rule]| rules.iter().any(|rule| rule.matches(name, input));
        // Unlike upstream, this pure policy cannot prove shell, wrapper or
        // external-tool calls read-only, or resolve an active plan file.
        if matches(&self.deny)
            || (matches!(self.mode, Mode::Plan)
                && !matches!(name, "Read" | "Glob" | "Grep" | "LSP" | "AskUserQuestion"))
        {
            Decision::Deny
        } else if matches(&self.ask) {
            Decision::Ask
        } else if matches(&self.allow) {
            Decision::Allow
        } else if matches!(self.mode, Mode::DontAsk) {
            Decision::Deny
        } else if matches!(name, "TodoWrite" | "TaskList" | "TaskGet" | "TaskCreate" | "TaskUpdate") {
            Decision::Allow
        } else {
            Decision::Ask
        }
    }
}

impl Rule {
    fn parse(rule: &str) -> Option<Self> {
        if rule.len() > MAX_RULE_BYTES {
            return None;
        }
        // Upstream treats both spellings as whole-tool selectors. Reject
        // all other content selectors instead of guessing at command/path
        // semantics or silently dropping a deny/ask constraint.
        let name = rule
            .strip_suffix("(*)")
            .or_else(|| rule.strip_suffix("()"))
            .unwrap_or(rule);
        if let Some(domain) = rule.strip_prefix("WebFetch(domain:").and_then(|s| s.strip_suffix(')')) {
            return crate::web::domain(domain).then(|| Self::Domain(domain.to_ascii_lowercase()));
        }
        if let Some(qualified) = name.strip_prefix("mcp__") {
            return match qualified.split_once("__") {
                None if identifier(qualified) => Some(Self::McpServer(qualified.into())),
                Some((server, "*")) if identifier(server) => Some(Self::McpServer(server.into())),
                Some((server, tool)) if identifier(server) && identifier(tool) => Some(Self::Tool(name.into())),
                _ => None,
            };
        }
        identifier(name).then(|| Self::Tool(canonical_name(name).into()))
    }

    fn matches(&self, name: &str, input: &Value) -> bool {
        match self {
            Self::Tool(tool) => tool == name,
            Self::Domain(domain) => {
                name == "WebFetch" && input["url"].as_str().is_some_and(|url| crate::web::host(url) == domain)
            }
            Self::McpServer(server) => name
                .strip_prefix("mcp__")
                .and_then(|qualified| qualified.split_once("__"))
                .is_some_and(|(candidate, tool)| candidate == server && identifier(tool)),
        }
    }
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

const ALIASES: &[(&str, &str)] = &[
    ("Task", "Agent"),
    ("KillShell", "TaskStop"),
    ("AgentOutputTool", "TaskOutput"),
    ("BashOutputTool", "TaskOutput"),
];
pub(crate) fn canonical_name(name: &str) -> &str {
    ALIASES
        .iter()
        .find_map(|&(alias, current)| (alias == name).then_some(current))
        .unwrap_or(name)
}
pub(crate) fn matches_tool(pattern: &regex::Regex, name: &str) -> bool {
    let name = canonical_name(name);
    pattern.is_match(name)
        || ALIASES
            .iter()
            .any(|&(alias, current)| current == name && pattern.is_match(alias))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restrictive_rules_win_over_whole_tool_and_server_allows() {
        let policy = Policy::parse(&json!({"permissions": {
            "allow": ["Bash(*)", "mcp__docs__*"],
            "ask": ["Bash()", "mcp__docs__write"],
            "deny": ["mcp__docs__delete"]
        }}))
        .unwrap();
        let input = json!({});
        for (name, expected) in [
            ("Bash", Decision::Ask),
            ("mcp__docs__write", Decision::Ask),
            ("mcp__docs__delete", Decision::Deny),
            ("mcp__docs__read", Decision::Allow),
            ("mcp__docstore__read", Decision::Ask),
        ] {
            assert_eq!(policy.decide(name, &input), expected, "{name}");
        }
    }

    #[test]
    fn plan_denies_mutations_even_when_rules_would_ask_or_allow() {
        let policy = Policy::parse(&json!({"permissions": {
            "defaultMode": "plan",
            "allow": ["Read", "Write", "mcp__docs"],
            "ask": ["Bash"]
        }}))
        .unwrap();
        for name in ["Write", "Bash", "mcp__docs__Read"] {
            assert_eq!(policy.decide(name, &json!({})), Decision::Deny, "{name}");
        }
        assert_eq!(
            policy.decide("Read", &json!({"file_path": "notes.md"})),
            Decision::Allow
        );
    }

    #[test]
    fn unsupported_constraints_cannot_fall_through_to_broad_allow() {
        for settings in [
            json!({"permissions": {"allow": ["Bash"], "deny": ["Bash(git push:*)"]}}),
            json!({"permissions": {"allow": ["Read"], "ask": ["Read(./private/**)"]}}),
            json!({"permissions": {"allow": ["Read(./notes.md)"]}}),
            json!({"permissions": {"defaultMode": "bypassPermissions"}}),
        ] {
            assert!(Policy::parse(&settings).is_err());
        }
    }

    #[test]
    fn unmatched_calls_respect_mode_and_legacy_denials() {
        let input = json!({});
        assert_eq!(Policy::default().decide("Read", &input), Decision::Ask);
        let policy = Policy::parse(&json!({"permissions": {
            "defaultMode": "dontAsk", "allow": ["Agent", "Read"], "deny": ["Task"]
        }}))
        .unwrap();
        assert_eq!(policy.decide("Glob", &input), Decision::Deny);
        assert_eq!(policy.decide("Agent", &input), Decision::Deny);
        assert_eq!(policy.decide("Read", &input), Decision::Allow);
    }

    #[test]
    fn resource_server_policy_honors_dont_ask_bare_allow_and_qualified_denies() {
        let dont_ask_bare = Policy::parse(&json!({"permissions": {
            "defaultMode": "dontAsk",
            "allow": ["Read", "ReadMcpResourceTool"]
        }}))
        .unwrap();
        assert!(dont_ask_bare.resource_server_allowed("docs", "ReadMcpResourceTool"));
        assert!(!dont_ask_bare.resource_server_allowed("docs", "ListMcpResourcesTool"));
        assert!(!dont_ask_bare.resource_server_allowed("", "ReadMcpResourceTool"));
        assert!(!dont_ask_bare.resource_server_allowed("bad__name", "ReadMcpResourceTool"));
        assert!(!dont_ask_bare.resource_server_allowed("bad/name", "ReadMcpResourceTool"));

        for deny in ["mcp__docs", "mcp__docs__*", "mcp__docs__ReadMcpResourceTool"] {
            let denied = Policy::parse(&json!({"permissions": {
                "defaultMode": "dontAsk",
                "allow": ["Read", "ReadMcpResourceTool"],
                "deny": [deny]
            }}))
            .unwrap();
            assert!(!denied.resource_server_allowed("docs", "ReadMcpResourceTool"), "{deny}");
            assert!(denied.resource_server_allowed("other", "ReadMcpResourceTool"), "{deny}");
        }

        let qualified_only_dont_ask = Policy::parse(&json!({"permissions": {
            "defaultMode": "dontAsk",
            "allow": ["mcp__docs__*", "mcp__docs__ReadMcpResourceTool"]
        }}))
        .unwrap();
        assert_eq!(
            qualified_only_dont_ask.decide("ReadMcpResourceTool", &json!({})),
            Decision::Deny
        );
        assert!(!qualified_only_dont_ask.resource_server_allowed("docs", "ReadMcpResourceTool"));

        let qualified_only_default = Policy::parse(&json!({"permissions": {
            "allow": ["mcp__docs__*", "mcp__docs__ReadMcpResourceTool"]
        }}))
        .unwrap();
        assert_eq!(
            qualified_only_default.decide("ReadMcpResourceTool", &json!({})),
            Decision::Ask
        );
    }
}
