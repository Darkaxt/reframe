//! Provider registry and fallback order adapted from OpenClaude WebSearchTool/providers/index.ts @ 2fb88b8.
use super::*;

pub(super) const MODES: &[&str] = &[
    "auto",
    "exa",
    "anysearch",
    "keenable",
    "tavily",
    "brave",
    "firecrawl",
    "you",
    "jina",
    "linkup",
    "mojeek",
    "bing",
    "aimlapi",
    "ollama",
    "ddg",
    "native",
    "gemini",
];
const AUTO: &[&str] = &[
    "exa",
    "ollama",
    "firecrawl",
    "tavily",
    "you",
    "jina",
    "brave",
    "bing",
    "mojeek",
    "linkup",
    "exa-free",
    "ddg",
];
const OPTIONS: &[&str] = &[
    "WEB_SEARCH_PROVIDER",
    "WEB_SEARCH_TIMEOUT_SEC",
    "EXA_FREE_TIER",
    "EXA_SEARCH_TYPE",
    "EXA_NUM_RESULTS",
    "ANYSEARCH_MAX_RESULTS",
    "FIRECRAWL_API_URL",
    "OLLAMA_BASE_URL",
    "OPENCLAUDE_USE_OPENAI",
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "OPENCLAUDE_PROVIDER_ROUTE_ID",
    "WEB_PROVIDER",
    "WEB_SEARCH_API",
    "WEB_URL_TEMPLATE",
    "WEB_METHOD",
    "WEB_QUERY_PARAM",
    "WEB_PARAMS",
    "WEB_HEADERS",
    "WEB_BODY_TEMPLATE",
    "WEB_JSON_PATH",
    "WEB_KEY",
    "WEB_AUTH_HEADER",
    "WEB_AUTH_SCHEME",
    "WEB_CUSTOM_ALLOW_HTTP",
    "WEB_CUSTOM_ALLOW_PRIVATE",
    "WEB_CUSTOM_ALLOW_ARBITRARY_HEADERS",
    "WEB_CUSTOM_TIMEOUT_SEC",
    "WEB_CUSTOM_MAX_BODY_KB",
    "GOOGLE_CSE_ID",
    "WEB_GEMINI_MODEL",
];

pub(super) struct Config {
    pub saved: Value,
    pub env: HashMap<String, String>,
    pub mode: String,
    pub native: Option<String>,
}

pub(super) fn key_name(mode: &str) -> String {
    if mode == "gemini" {
        "WEB_GEMINI_API_KEY".into()
    } else {
        format!("{}_API_KEY", mode.to_ascii_uppercase())
    }
}

fn option_names() -> impl Iterator<Item = String> {
    OPTIONS.iter().map(|s| s.to_string()).chain(
        MODES
            .iter()
            .filter(|s| !matches!(**s, "auto" | "ddg" | "native"))
            .map(|s| key_name(s)),
    )
}

pub(crate) fn trusted_options(layer: &Value) -> Value {
    let mut result = json!({});
    for key in option_names() {
        if let Some(value) = layer[&key].as_str() {
            result[key] = json!(value);
        }
    }
    result
}

impl Config {
    pub fn load(session: &Session) -> Result<Self> {
        let provider = &session.provider;
        let mut saved = store::read()?;
        let mut env = HashMap::new();
        let mut explicit = Vec::new();
        for name in option_names() {
            if let Some(value) = session.search_settings[&name].as_str() {
                explicit.push(name.clone());
                env.insert(name, value.to_owned());
            } else if let Ok(value) = std::env::var(&name) {
                env.insert(name, value);
            }
        }
        saved["explicitOptions"] = json!(explicit);
        if !env.contains_key("WEB_GEMINI_API_KEY") && saved["keys"]["WEB_GEMINI_API_KEY"].is_null() {
            if let Ok(value) = std::env::var("GEMINI_API_KEY") {
                env.insert("WEB_GEMINI_API_KEY".into(), value);
            }
        }
        let mode = env
            .get("WEB_SEARCH_PROVIDER")
            .map(String::as_str)
            .or_else(|| saved["mode"].as_str())
            .unwrap_or("auto")
            .to_owned();
        let native = matches!(provider.name.as_str(), "anthropic" | "chatgpt").then(|| provider.name.clone());
        Ok(Self {
            saved,
            env,
            mode,
            native,
        })
    }
    pub fn get(&self, name: &str) -> &str {
        self.env.get(name).map(String::as_str).unwrap_or_default().trim()
    }
    pub fn key(&self, name: &str) -> &str {
        let var = key_name(name);
        let key = self
            .env
            .get(&var)
            .map(String::as_str)
            .or_else(|| self.saved["keys"][&var].as_str())
            .unwrap_or_default()
            .trim();
        if matches!(key.to_ascii_lowercase().as_str(), "null" | "undefined" | "sua_chave") {
            ""
        } else {
            key
        }
    }
    pub fn number(&self, name: &str, default: u64, max: u64) -> u64 {
        self.get(name)
            .parse()
            .ok()
            .filter(|v| (1..=max).contains(v))
            .unwrap_or(default)
    }
    pub fn effective(&self) -> &str {
        if self.mode == "custom" || MODES.contains(&self.mode.as_str()) {
            &self.mode
        } else {
            "auto"
        }
    }
    pub fn base(&self) -> &str {
        let base = self.get("OPENAI_BASE_URL");
        if base.is_empty() {
            self.get("OPENAI_API_BASE")
        } else {
            base
        }
    }
    pub fn local_ollama(&self) -> Option<&str> {
        let explicit = self.get("OLLAMA_BASE_URL");
        let base = if explicit.is_empty() { self.base() } else { explicit };
        let uri = URI::try_from(base).ok()?;
        let host = uri.host()?.to_string().to_ascii_lowercase();
        if host.is_empty()
            || !matches!(uri.scheme().as_str(), "http" | "https")
            || uri.username().is_some()
            || uri.password().is_some()
            || uri.fragment().is_some()
            || uri.query().is_some()
            || base.contains('\\')
        {
            return None;
        }
        if !explicit.is_empty() {
            return Some(base);
        }
        let marked = self.get("OPENCLAUDE_PROVIDER_ROUTE_ID").eq_ignore_ascii_case("ollama")
            || uri.port() == Some(11434)
            || host.split('.').any(|s| s == "ollama")
            || uri
                .path()
                .to_string()
                .split('/')
                .any(|s| s.eq_ignore_ascii_case("ollama"));
        (marked
            && matches!(
                self.get("OPENCLAUDE_USE_OPENAI").to_ascii_lowercase().as_str(),
                "1" | "yes" | "on" | "true"
            ))
        .then_some(base)
    }
    pub fn firecrawl_base(&self) -> Result<(&str, bool)> {
        let base = self.get("FIRECRAWL_API_URL").trim_end_matches('/');
        let cloud = "https://api.firecrawl.dev";
        if base.is_empty() {
            return Ok((cloud, false));
        }
        let uri = URI::try_from(base).map_err(|_| "Invalid Firecrawl base")?;
        let host = uri.host().ok_or("Missing Firecrawl host")?.to_string();
        if host.is_empty()
            || !matches!(uri.scheme().as_str(), "http" | "https")
            || uri.username().is_some()
            || uri.password().is_some()
            || uri.fragment().is_some()
            || uri.query().is_some()
            || base.contains('\\')
        {
            return Err("Invalid Firecrawl base".into());
        }
        if host.trim_end_matches('.').eq_ignore_ascii_case("api.firecrawl.dev") {
            if uri.scheme().as_str() != "https"
                || !matches!(uri.port(), None | Some(443))
                || !matches!(uri.path().to_string().as_str(), "" | "/")
            {
                return Err("Invalid Firecrawl cloud base".into());
            }
            return Ok((cloud, false));
        }
        Ok((base, true))
    }
    pub fn ready(&self, name: &str) -> bool {
        match name {
            "native" => self.native.is_some(),
            "auto" | "ddg" | "anysearch" | "keenable" => true,
            "exa-free" => !matches!(
                self.get("EXA_FREE_TIER").to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            ),
            "ollama" => self.local_ollama().is_some() || !self.key(name).is_empty(),
            "firecrawl" => self
                .firecrawl_base()
                .is_ok_and(|(_, private)| private == self.key(name).is_empty()),
            "custom" => ["WEB_PROVIDER", "WEB_SEARCH_API", "WEB_URL_TEMPLATE"]
                .iter()
                .any(|k| !self.get(k).is_empty()),
            "aimlapi" => self.toolbox_key().is_ok(),
            _ => !self.key(name).is_empty(),
        }
    }
    pub fn toolbox_key(&self) -> Result<String> {
        let canonical = URI::try_from(self.base()).is_ok_and(|uri| {
            uri.scheme().as_str().eq_ignore_ascii_case("https")
                && uri
                    .host()
                    .is_some_and(|h| h.to_string().eq_ignore_ascii_case("api.aimlapi.com"))
                && matches!(uri.port(), None | Some(443))
                && uri.username().is_none()
                && uri.password().is_none()
                && uri.query().is_none()
                && uri.fragment().is_none()
                && matches!(uri.path().to_string().as_str(), "/v1" | "/v1/")
        });
        if self.get("OPENCLAUDE_PROVIDER_ROUTE_ID") == "aimlapi" && !self.base().is_empty() && !canonical {
            return Err("Refusing proxy credentials for Toolbox".into());
        }
        let usable = |raw: &str| {
            raw.split(',')
                .map(str::trim)
                .find(|s| !matches!(s.to_ascii_lowercase().as_str(), "" | "null" | "undefined" | "sua_chave"))
                .map(str::to_owned)
        };
        usable(self.key("aimlapi"))
            .or_else(|| {
                if canonical {
                    usable(&std::env::var("OPENAI_API_KEY").ok()?)
                } else {
                    None
                }
            })
            .ok_or_else(|| "Configure the AI/ML API provider first".into())
    }
    pub fn chain(&self) -> Result<Vec<&'static str>> {
        let mode = self.effective();
        let mut entries = match mode {
            "auto" if self.native.is_some() => vec!["native"],
            "auto" => AUTO.iter().copied().filter(|n| self.ready(n)).collect(),
            "gemini" => vec!["gemini", "brave", "ddg"],
            "exa" if !self.ready("exa") && self.ready("exa-free") => vec!["exa-free"],
            "custom" if self.ready(mode) => vec!["custom"],
            "native" if self.native.is_none() => {
                return Err("Built-in search unavailable on this model; use /search auto".into())
            }
            _ if self.ready(mode) => vec![MODES.iter().copied().find(|m| *m == mode).ok_or("Unknown provider")?],
            _ => {
                return Err(format!(
                    "Search provider {mode} is not configured. See /search help or select /search auto."
                ))
            }
        };
        if let Some(i) = entries.iter().position(|&n| n == "ollama") {
            entries.remove(i);
            if !self.key("ollama").is_empty() {
                entries.insert(i, "ollama");
            }
            if self.local_ollama().is_some() {
                entries.insert(i, "ollama-local");
            }
        }
        Ok(entries)
    }
}

pub(super) struct Request {
    pub name: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    pub private: bool,
    pub timeout: Duration,
}
impl Request {
    pub fn new(name: &'static str, url: impl Into<String>, cfg: &Config) -> Self {
        Self {
            name,
            url: url.into(),
            headers: vec![("accept".into(), "application/json".into())],
            body: None,
            private: false,
            timeout: Duration::from_secs(cfg.number("WEB_SEARCH_TIMEOUT_SEC", 15, 300)),
        }
    }
    pub fn header(&mut self, key: &str, value: impl Into<String>) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        self.headers.push((key.into(), value.into()));
    }
    pub fn post(&mut self, data: Value) {
        self.header("content-type", "application/json");
        self.body = Some(data.to_string());
    }
    pub fn origin(&self) -> Result<String> {
        let url = URI::try_from(self.url.as_str()).map_err(|_| "Invalid search endpoint")?;
        if url.username().is_some()
            || url.password().is_some()
            || url.fragment().is_some()
            || self.url.contains(['\\', '\r', '\n'])
        {
            return Err("Invalid search destination".into());
        }
        let scheme = url.scheme().as_str();
        if scheme != "https" && !(scheme == "http" && (self.private || self.name == "custom")) {
            return Err("Search requires HTTPS".into());
        }
        Ok(format!("{scheme}://{}", url.authority().ok_or("Missing search host")?))
    }
}

pub(super) enum Outcome {
    Found(Evidence),
    Capacity,
    Unavailable(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_exa_is_never_an_explicit_or_auto_destination() {
        let mut cfg = Config {
            env: HashMap::from([
                ("EXA_FREE_TIER".into(), " No ".into()),
                ("TAVILY_API_KEY".into(), "test".into()),
            ]),
            saved: json!({}),
            mode: "exa".into(),
            native: None,
        };
        assert!(cfg.chain().is_err());
        cfg.mode = "auto".into();
        assert_eq!(cfg.chain().unwrap(), ["tavily", "ddg"]);
        cfg.native = Some("chatgpt".into());
        assert_eq!(cfg.chain().unwrap(), ["native"]);
    }
}
