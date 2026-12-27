use super::*;

#[derive(Default)]
struct Review {
    approvals: Vec<Value>,
    progress: Vec<Value>,
}
impl Ui for Review {
    fn approve(&mut self, name: &str, input: &Value) -> bool {
        assert_eq!(name, "WebSearch");
        self.approvals.push(input.clone());
        false
    }
    fn delta(&mut self, _: &str) -> Result<()> {
        panic!("Search content leaked to the model stream")
    }
    fn status(&mut self, v: Value) -> Result<()> {
        self.progress.push(v);
        Ok(())
    }
}
fn session(dir: &Path) -> Session {
    let path = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    let provider = Provider::new("chatgpt", "codexplan", None).unwrap();
    Session::open(dir, &path, false, provider, Arc::default()).unwrap()
}
fn config(mode: &str) -> Config {
    Config {
        saved: json!({"version":1,"keys":{},"usage":{}}),
        env: HashMap::new(),
        mode: mode.into(),
        native: None,
    }
}

#[test]
fn one_approval_per_child_and_root_even_with_an_allow_rule() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path());
    let mut ui = Review::default();
    let input = json!({"query":"example"});
    s.policy = permissions::Policy::parse(&json!({"permissions":{"allow":["WebSearch"]}})).unwrap();
    for child in [true, false] {
        assert_eq!(
            s.call("WebSearch", &input, "test", &mut ui, child).unwrap_err(),
            "User rejected tool use"
        );
    }
    assert_eq!(ui.approvals.len(), 2);
    assert_eq!(ui.approvals[0]["child"], true);
    assert_eq!(ui.approvals[1]["child"], false);
    s.policy = permissions::Policy::parse(&json!({"permissions":{"deny":["WebSearch"]}})).unwrap();
    assert!(s.call("WebSearch", &input, "test", &mut ui, false).is_err());
    assert_eq!(ui.approvals.len(), 2);
    assert!(ui.progress.is_empty());
}

#[test]
fn actual_dispatch_stops_on_grounding_denial_or_uncertainty_and_only_spends_confirmed_credit() {
    for (case, expected) in [
        ("grounded", vec!["gemini"]),
        ("exhausted", vec!["gemini", "brave"]),
        ("depleted", vec!["gemini", "brave", "ddg"]),
        ("stale", vec!["gemini", "ddg"]),
        ("denied", vec!["gemini"]),
        ("uncertain", vec!["gemini"]),
        ("cancelled", vec!["gemini"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = session(dir.path());
        let mut cfg = config("gemini");
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        cfg.saved = store::update(dir.path(), |state| {
            state["keys"] = json!({"WEB_GEMINI_API_KEY":"synthetic-google","BRAVE_API_KEY":"synthetic-brave"});
            state["limits"] = json!({"gemini":1,"brave":1});
            store::confirm(
                state,
                json!({"promo_only":true,"grant":"G","account":"one","remaining":1,"start":now-100000,"end":now+1000}),
                if case == "stale" { now - 90000 } else { now },
            )?;
            Ok(state.clone())
        })
        .unwrap();
        let q = Query::parse(&json!({"query":"example","blocked_domains":["denied.test"]})).unwrap();
        let payload = json!({"tool_use_id":"one"});
        let ctx = Run {
            session: &s,
            cfg: &cfg,
            q: &q,
            payload: &payload,
            dir: dir.path().to_owned(),
        };
        let requests = cfg
            .chain()
            .unwrap()
            .into_iter()
            .map(|name| adapters::build(name, &cfg, &q).unwrap())
            .collect();
        let mut ui = Review::default();
        let mut sent = Vec::new();
        let result = run(&ctx, requests, &mut ui, |r, _, uncertain| {
            if case == "uncertain" {
                *uncertain = Transmission::Uncertain;
            }
            sent.push(r.name);
            let (code, data) = match r.name {
                "gemini" => {
                    assert!(r
                        .headers
                        .iter()
                        .any(|(k, v)| k == "x-goog-api-key" && v == "synthetic-google"));
                    assert!(r.body.as_ref().unwrap().contains("google_search"));
                    match case {
                        "uncertain" => return Err("Uncertain send".into()),
                        "denied" => (403, json!({"error":"synthetic-google"})),
                        "grounded" => (
                            200,
                            json!({"candidates":[{"finishReason":"STOP","groundingMetadata":{"groundingChunks":[{"web":{"uri":"https://ok.test/"}},{"web":{"uri":"https://denied.test/"}}]}}]}),
                        ),
                        _ => {
                            if case == "cancelled" {
                                s.cancel.store(true, Ordering::Release);
                            }
                            (429, json!({"error":{"status":"RESOURCE_EXHAUSTED"}}))
                        }
                    }
                }
                "brave" => {
                    assert!(r
                        .headers
                        .iter()
                        .any(|(k, v)| k == "x-subscription-token" && v == "synthetic-brave"));
                    if case == "depleted" {
                        (402, json!({"error":{"code":"CREDIT_EXHAUSTED"}}))
                    } else {
                        (200, json!({"web":{"results":[{"url":"https://ok.test/"}]}}))
                    }
                }
                "ddg" => {
                    assert!(r.url.contains("kp=1"));
                    return Ok((200, br#"<a class="result__a" href="https://ok.test/">OK</a>"#.to_vec()));
                }
                _ => unreachable!(),
            };
            Ok((code, data.to_string().into_bytes()))
        });
        assert_eq!(sent, expected, "{case}");
        assert!(ui.progress.iter().all(|e| e["tool_use_id"] == "one"));
        assert!(!format!("{result:?}").contains("synthetic-"));
        let pending = store::update(dir.path(), |v| {
            Ok(v["usage"]["gemini"]["pending"].as_object().unwrap().len())
        })
        .unwrap();
        assert_eq!(pending, usize::from(case == "uncertain"), "{case}");
        if matches!(case, "denied" | "cancelled" | "uncertain") {
            assert!(result.is_err());
            continue;
        }
        let text = result.unwrap();
        assert!(!text.contains("denied.test"));
        let data: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(data["searches"], 1);
        assert_eq!(data["provider"], *expected.last().unwrap());
        assert_eq!(data["sources"][0]["url"], "https://ok.test/");
        if expected.contains(&"brave") {
            assert!(store::Reservation::take(dir.path(), "brave", &cfg.saved).is_err());
        }
    }
}

#[test]
fn reject_private_header_values_before_clipping_or_decoding() {
    let cfg = config("custom");
    let mut req = Request::new("custom", "https://example.test/", &cfg);
    req.header("Authorization", "Token synthetic-canary");
    let body = format!(r#"{{"title":"{}synthetic-\u0063anary"}}"#, "a".repeat(508));
    assert!(reject_echo(&req, &cfg, body.as_bytes()).is_err());
    req.header("accept-language", "en");
    assert!(reject_echo(&req, &cfg, b"Open data").is_ok());
}

#[test]
fn local_endpoint_and_toolbox_eligibility_are_independent() {
    let mut cfg = config("ollama");
    cfg.env.insert("OLLAMA_BASE_URL".into(), "invalid".into());
    cfg.env.insert("OLLAMA_API_KEY".into(), "undefined".into());
    assert!(cfg.chain().is_err());
    cfg.env.insert("OLLAMA_API_KEY".into(), "hosted".into());
    assert_eq!(cfg.chain().unwrap(), ["ollama"]);
    cfg.env.insert("OPENCLAUDE_PROVIDER_ROUTE_ID".into(), "aimlapi".into());
    cfg.env.insert("AIMLAPI_API_KEY".into(), "fixture".into());
    for (url, ready) in [
        ("https://API.AIMLAPI.COM:443/v1/", true),
        ("https://api.aimlapi.com/v1//", false),
    ] {
        cfg.env.insert("OPENAI_BASE_URL".into(), url.into());
        assert_eq!(cfg.ready("aimlapi"), ready);
    }
}

#[test]
fn local_ollama_falls_back_only_before_send_or_without_usable_rows() {
    let dir = tempfile::tempdir().unwrap();
    let session = session(dir.path());
    let mut cfg = config("ollama");
    cfg.env
        .insert("OLLAMA_BASE_URL".into(), "http://localhost:11434".into());
    let q = Query::parse(&json!({"query":"fixture","blocked_domains":["bad.test"]})).unwrap();
    let payload = json!({"tool_use_id":"local"});
    for (case, hosted) in [
        ("empty", false),
        ("offline", true),
        ("filtered", false),
        ("unusable", true),
        ("uncertain", false),
    ] {
        if case != "empty" {
            cfg.env.insert("OLLAMA_API_KEY".into(), "synthetic-hosted".into());
        }
        let ctx = Run {
            session: &session,
            cfg: &cfg,
            q: &q,
            payload: &payload,
            dir: dir.path().to_owned(),
        };
        let requests = cfg
            .chain()
            .unwrap()
            .into_iter()
            .map(|name| adapters::build(name, &cfg, &q).unwrap())
            .collect();
        let mut used = false;
        let result = run(&ctx, requests, &mut Review::default(), |r, _, tx| {
            if r.name == "ollama" {
                used = true;
                return Ok((200, br#"{"results":[]}"#.to_vec()));
            }
            match case {
                "offline" | "uncertain" => {
                    *tx = if case == "offline" {
                        Transmission::Unavailable
                    } else {
                        Transmission::Uncertain
                    };
                    Err("offline".into())
                }
                "filtered" => Ok((200, br#"{"results":[{"url":"https://bad.test/"}]}"#.to_vec())),
                "unusable" => Ok((200, b"{}".to_vec())),
                _ => Ok((200, br#"{"results":[]}"#.to_vec())),
            }
        });
        assert_eq!(used, hosted, "{case}");
        assert_eq!(result.is_err(), case == "uncertain", "{case}");
    }
    cfg.env
        .insert("FIRECRAWL_API_URL".into(), "https://api.firecrawl.dev/".into());
    assert!(!cfg.ready("firecrawl"));
    cfg.env
        .insert("FIRECRAWL_API_URL".into(), "http://localhost:3000".into());
    assert!(cfg.ready("firecrawl"));
    cfg.env.remove("OLLAMA_BASE_URL");
    cfg.env.remove("OLLAMA_API_KEY");
    cfg.env.insert("EXA_FREE_TIER".into(), "off".into());
    for (mode, failure, fallback) in [
        ("auto", Transmission::Unavailable, true),
        ("firecrawl", Transmission::Unavailable, false),
        ("auto", Transmission::Definite, false),
        ("auto", Transmission::Uncertain, false),
    ] {
        cfg.mode = mode.into();
        let ctx = Run {
            session: &session,
            cfg: &cfg,
            q: &q,
            payload: &payload,
            dir: dir.path().to_owned(),
        };
        let requests = cfg
            .chain()
            .unwrap()
            .into_iter()
            .map(|name| adapters::build(name, &cfg, &q).unwrap())
            .collect();
        let mut sent = Vec::new();
        let result = run(&ctx, requests, &mut Review::default(), |r, _, tx| {
            sent.push(r.name);
            if r.name == "firecrawl" {
                *tx = failure;
                return Err(failure.message());
            }
            Ok((200, br#"<a class="result__a" href="https://ok.test/">OK</a>"#.to_vec()))
        });
        assert_eq!(sent.contains(&"ddg"), fallback);
        assert_eq!(result.is_ok(), fallback);
    }
}

#[test]
fn captured_adapter_destinations_keep_keys_and_domain_filters_separate() {
    let mut c = config("auto");
    c.env
        .insert("OLLAMA_BASE_URL".into(), "http://localhost:11434/v1".into());
    c.env.insert("OPENCLAUDE_PROVIDER_ROUTE_ID".into(), "aimlapi".into());
    c.env.insert("OPENAI_BASE_URL".into(), "https://proxy.test/v1".into());
    let q = Query::parse(&json!({"query":"alpha & beta","allowed_domains":["Ok.test"]})).unwrap();
    for &name in route::MODES
        .iter()
        .filter(|n| !matches!(**n, "native" | "auto" | "ddg"))
    {
        c.env.insert(route::key_name(name), format!("dummy-{name}"));
    }
    assert!(!c.ready("aimlapi"));
    let chain = c.chain().unwrap();
    assert_eq!(&chain[..4], &["exa", "ollama-local", "ollama", "firecrawl"]);
    for name in chain.into_iter().chain(["anysearch", "keenable"]) {
        let req = adapters::build(name, &c, &q).unwrap();
        assert!(!req.origin().unwrap().contains("dummy"));
        for (_, v) in &req.headers {
            if v.contains("dummy") {
                assert!(v.ends_with(&format!("dummy-{name}")));
            }
        }
        if name == "ollama-local" {
            assert_eq!(req.url, "http://localhost:11434/api/experimental/web_search");
        }
        if name == "exa" {
            assert!(req.body.unwrap().contains("includeDomains"));
        }
    }
}
