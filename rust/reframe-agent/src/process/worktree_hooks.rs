// Worktree hook execution adapted from https://github.com/Twigpine/openclaude/blob/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src/utils/hooks.ts
use super::{
    bounded_message, checkpoint, hook_command, inside, one_shot, redact, Extensions, Hook, Result, INPUT, OUTPUT,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod register;

const WORKTREE_CREATE: &str = "WorktreeCreate";
const WORKTREE_REMOVE: &str = "WorktreeRemove";
const OVERALL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpHook {
    pub(crate) url: String,
    pub(crate) headers: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpHookRequest {
    pub(crate) url: String,
    pub(crate) headers: BTreeMap<String, String>,
    pub(crate) body: Vec<u8>,
}

type WorktreeCallbackFn = Arc<dyn Fn(&Value, Instant, &AtomicBool) -> Result<Value> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct WorktreeCallback {
    pub(crate) event: String,
    pub(crate) plugin_root: Option<String>,
    pub(crate) timeout: Duration,
    pub(crate) handler: WorktreeCallbackFn,
}

enum WorktreeAdapter<'a> {
    Command(&'a Hook),
    Http(&'a Hook, &'a HttpHook),
    Callback(&'a WorktreeCallback),
}

pub(crate) fn parse_http_hook(fields: &Map<String, Value>) -> Result<(HttpHook, u64)> {
    if fields
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "url" | "timeout" | "headers"))
    {
        return Err("unsupported HTTP worktree hook field".into());
    }
    let url = fields
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= INPUT
                && !s.contains('\0')
                && !s.chars().any(char::is_control)
                && (s.starts_with("https://") || s.starts_with("http://"))
        })
        .ok_or("expected valid http(s) URL for HTTP worktree hook")?;
    let seconds = match fields.get("timeout") {
        None => 30,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=60).contains(n))
            .ok_or("hook timeout must be 1..=60 seconds")?,
    };
    let mut headers = BTreeMap::new();
    if let Some(raw_headers) = fields.get("headers") {
        let map = raw_headers
            .as_object()
            .ok_or("expected headers object for HTTP worktree hook")?;
        for (k, v) in map {
            let val = v
                .as_str()
                .filter(|s| !s.contains('\0') && !s.chars().any(char::is_control))
                .ok_or("expected valid string header value for HTTP worktree hook")?;
            headers.insert(k.clone(), val.to_owned());
        }
    }
    let http = HttpHook {
        url: url.to_owned(),
        headers,
    };
    validate_http_destination_and_headers(&http.url, &http.headers)?;
    Ok((http, seconds))
}

impl Extensions {
    pub(crate) fn set_managed_hooks_only(&mut self, managed_only: bool) {
        self.managed_hooks_only = managed_only;
    }

    pub(crate) fn register_worktree_callback(&mut self, callback: WorktreeCallback) -> Result<()> {
        if !matches!(callback.event.as_str(), WORKTREE_CREATE | WORKTREE_REMOVE) {
            return Err(format!("Unsupported worktree hook event: {}", callback.event));
        }
        // The same limits as a configured hook.
        if !(Duration::from_secs(1)..=Duration::from_secs(60)).contains(&callback.timeout) {
            return Err("hook timeout must be 1..=60 seconds".into());
        }
        self.worktree_callbacks.push(callback);
        Ok(())
    }

    pub(crate) fn has_worktree_create(&self) -> bool {
        self.filtered_worktree_adapters(WORKTREE_CREATE)
            .map_or(true, |adapters| !adapters.is_empty())
    }

    pub(crate) fn has_worktree_remove(&self) -> bool {
        self.filtered_worktree_adapters(WORKTREE_REMOVE)
            .map_or(true, |adapters| !adapters.is_empty())
    }

    /// As shown for consent: secrets in the address stay hidden, the request keeps them.
    pub(crate) fn worktree_http_destinations(&self, event: &str) -> Result<Vec<String>> {
        let adapters = self.filtered_worktree_adapters(event)?;
        Ok(adapters
            .into_iter()
            .filter_map(|adapter| match adapter {
                WorktreeAdapter::Http(_, http) => Some(redact::url(&http.url)),
                _ => None,
            })
            .collect())
    }

    pub(crate) fn worktree_hook_approved(
        &self,
        event: &str,
        payload: &Value,
        cancel: &AtomicBool,
        approve_http: impl FnMut(&str, &Value) -> Result<()>,
    ) -> Result<String> {
        self.worktree_hook_with_approval(event, payload, cancel, approve_http, send_http_hook)
    }

    pub(crate) fn worktree_hook_with_approval<A, H>(
        &self,
        event: &str,
        payload: &Value,
        cancel: &AtomicBool,
        approve_http: A,
        http_transport: H,
    ) -> Result<String>
    where
        A: FnMut(&str, &Value) -> Result<()>,
        H: FnMut(&HttpHookRequest, Instant, &AtomicBool) -> Result<String>,
    {
        let (input_value, bytes, cwd) = prepare_worktree_input(event, payload)?;
        let exec_root = self.root.moved_to(Path::new(&cwd))?;
        if event == WORKTREE_REMOVE {
            if let Some(target) = payload.get("worktree_path").and_then(Value::as_str).map(str::trim) {
                validate_remove_root(&exec_root.canonical, Path::new(target))?;
            }
        }
        let adapters = self.select_worktree_adapters(event)?;
        let overall = Instant::now() + OVERALL_TIMEOUT;
        run_worktree_adapters(
            event,
            &adapters,
            &input_value,
            &bytes,
            overall,
            cancel,
            |hook, input, until| {
                let mut cmd = hook_command(&exec_root, &hook.command)?;
                if let Some(plugin_root) = &hook.plugin_root {
                    cmd.env("CLAUDE_PLUGIN_ROOT", plugin_root);
                }
                one_shot(cmd, Some(input.to_vec()), until, cancel)
            },
            approve_http,
            http_transport,
        )
    }

    fn filtered_worktree_adapters(&self, event: &str) -> Result<Vec<WorktreeAdapter<'_>>> {
        let mut selected = Vec::new();
        for hook in self.hooks.iter().filter(|h| h.event == event) {
            if self.managed_hooks_only && hook.plugin_root.is_some() {
                continue;
            }
            if hook.matcher.is_some() {
                return Err(format!("{event} hook does not support scoped matchers"));
            }
            if let Some(http) = &hook.http {
                selected.push(WorktreeAdapter::Http(hook, http));
            } else {
                selected.push(WorktreeAdapter::Command(hook));
            }
        }
        for cb in self.worktree_callbacks.iter().filter(|c| c.event == event) {
            if self.managed_hooks_only && cb.plugin_root.is_some() {
                continue;
            }
            selected.push(WorktreeAdapter::Callback(cb));
        }
        Ok(selected)
    }

    fn select_worktree_adapters(&self, event: &str) -> Result<Vec<WorktreeAdapter<'_>>> {
        let selected = self.filtered_worktree_adapters(event)?;
        if selected.is_empty() {
            return Err(format!("{event} hook is not configured"));
        }
        Ok(selected)
    }
}

fn validate_http_destination_and_headers(url: &str, headers: &BTreeMap<String, String>) -> Result<()> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| "invalid HTTP worktree hook destination URL".to_owned())?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err("HTTP worktree hook destination must use http or https".into());
    }
    let authority = uri
        .authority()
        .ok_or_else(|| "HTTP worktree hook destination missing host".to_owned())?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return Err("HTTP worktree hook destination must not embed credentials".into());
    }
    for (k, v) in headers {
        if k.is_empty()
            || k.contains('\0')
            || k.chars().any(char::is_control)
            || v.contains('\0')
            || v.chars().any(char::is_control)
        {
            return Err("invalid HTTP worktree hook header".into());
        }
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "te"
                | "upgrade"
                | "proxy-connection"
                | "keep-alive"
        ) {
            return Err(format!("forbidden HTTP worktree hook header `{k}`"));
        }
    }
    Ok(())
}

fn validate_http_request(req: &HttpHookRequest) -> Result<()> {
    validate_http_destination_and_headers(&req.url, &req.headers)
}

fn send_http_hook(req: &HttpHookRequest, until: Instant, cancel: &AtomicBool) -> Result<String> {
    checkpoint(cancel, until)?;
    validate_http_request(req)?;
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("process deadline exceeded".into());
    }
    let agent = ureq::Agent::config_builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(remaining))
        .build()
        .new_agent();
    let mut call = agent.post(&req.url).header("content-type", "application/json");
    for (k, v) in &req.headers {
        call = call.header(k.as_str(), v.as_str());
    }
    let mut response = call.send(req.body.as_slice()).map_err(|e| match e {
        ureq::Error::StatusCode(n) => format!("HTTP worktree hook returned status {n}"),
        _ => "HTTP worktree hook request failed".to_owned(),
    })?;
    checkpoint(cancel, until)?;
    if !response.status().is_success() {
        return Err(format!(
            "HTTP worktree hook returned status {}",
            response.status().as_u16()
        ));
    }
    let mut data = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take((OUTPUT + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| "HTTP worktree hook response read failed".to_owned())?;
    checkpoint(cancel, until)?;
    if data.len() > OUTPUT {
        return Err("HTTP worktree hook response exceeded output limit".into());
    }
    String::from_utf8(data).map_err(|_| "HTTP worktree hook response was not valid UTF-8".to_owned())
}

fn validate_remove_root(exec_root: &Path, worktree_path: &Path) -> Result<()> {
    let target = worktree_path
        .canonicalize()
        .unwrap_or_else(|_| worktree_path.to_path_buf());
    if !exec_root.as_os_str().is_empty() && inside(exec_root, &target) {
        return Err("WorktreeRemove hook execution root cannot be inside the worktree being removed".into());
    }
    Ok(())
}

fn non_empty_string<'a>(obj: &'a Map<String, Value>, key: &str) -> Result<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("expected non-empty string field `{key}` in worktree hook payload"))
}

fn prepare_worktree_input(event: &str, payload: &Value) -> Result<(Value, Vec<u8>, String)> {
    if !matches!(event, WORKTREE_CREATE | WORKTREE_REMOVE) {
        return Err(format!("Unsupported worktree hook event: {event}"));
    }
    let mut input = payload
        .as_object()
        .cloned()
        .ok_or_else(|| "expected hook payload object".to_owned())?;
    let cwd = non_empty_string(&input, "cwd")?.to_owned();
    match event {
        WORKTREE_CREATE => {
            non_empty_string(&input, "name")?;
        }
        WORKTREE_REMOVE => {
            non_empty_string(&input, "worktree_path")?;
        }
        _ => unreachable!(),
    }
    input.insert("hook_event_name".into(), json!(event));
    let input_value = Value::Object(input);
    let mut bytes = bounded_message(&input_value, INPUT)?;
    bytes.push(b'\n');
    Ok((input_value, bytes, cwd))
}

fn extract_structured_worktree_path(value: &Value) -> Result<Option<String>> {
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    if obj.get("decision").and_then(Value::as_str) == Some("block") {
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("blocked by worktree hook");
        return Err(reason.to_owned());
    }
    let Some(specific) = obj.get("hookSpecificOutput").and_then(Value::as_object) else {
        return Ok(None);
    };
    if specific.get("hookEventName").and_then(Value::as_str) != Some(WORKTREE_CREATE) {
        return Ok(None);
    }
    Ok(specific
        .get("worktreePath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

#[allow(clippy::too_many_arguments)]
fn run_worktree_adapters<C, A, H>(
    event: &str,
    adapters: &[WorktreeAdapter<'_>],
    input_value: &Value,
    input_bytes: &[u8],
    overall: Instant,
    cancel: &AtomicBool,
    mut run_command: C,
    mut approve_http: A,
    mut http_transport: H,
) -> Result<String>
where
    C: FnMut(&Hook, &[u8], Instant) -> Result<(String, String)>,
    A: FnMut(&str, &Value) -> Result<()>,
    H: FnMut(&HttpHookRequest, Instant, &AtomicBool) -> Result<String>,
{
    let mut failures = Vec::new();
    let mut last_output = String::new();

    for adapter in adapters {
        checkpoint(cancel, overall)?;
        let timeout = match adapter {
            WorktreeAdapter::Command(h) | WorktreeAdapter::Http(h, _) => h.timeout,
            WorktreeAdapter::Callback(c) => c.timeout,
        };
        let until = overall.min(Instant::now() + timeout);

        let step: Result<Option<String>> = match adapter {
            WorktreeAdapter::Command(hook) => run_command(hook, input_bytes, until).map(|(stdout, _)| {
                let trimmed = stdout.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }),
            WorktreeAdapter::Callback(cb) => (cb.handler)(input_value, until, cancel).and_then(|value| {
                // In-process code cannot be killed, but a late or cancelled answer counts as little as a killed command's.
                checkpoint(cancel, until)?;
                if event == WORKTREE_CREATE {
                    extract_structured_worktree_path(&value)
                } else {
                    if value.get("decision").and_then(Value::as_str) == Some("block") {
                        return Err(value
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("blocked by worktree hook")
                            .to_owned());
                    }
                    Ok(value
                        .get("systemMessage")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned))
                }
            }),
            WorktreeAdapter::Http(_, http) => {
                let req = HttpHookRequest {
                    url: http.url.clone(),
                    headers: http.headers.clone(),
                    body: input_bytes.to_vec(),
                };
                validate_http_request(&req).and_then(|()| {
                    approve_http(&redact::url(&http.url), input_value).and_then(|()| {
                        let body = http_transport(&req, until, cancel)?;
                        if event == WORKTREE_CREATE {
                            // Never treat raw HTTP text as a worktree path; require structured JSON.
                            let parsed: Value = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
                            extract_structured_worktree_path(&parsed)
                        } else {
                            if let Ok(parsed) = serde_json::from_str::<Value>(body.trim()) {
                                if parsed.get("decision").and_then(Value::as_str) == Some("block") {
                                    return Err(parsed
                                        .get("reason")
                                        .and_then(Value::as_str)
                                        .unwrap_or("blocked by HTTP worktree hook")
                                        .to_owned());
                                }
                            }
                            let trimmed = body.trim();
                            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
                        }
                    })
                })
            }
        };

        match step {
            Ok(Some(out)) => {
                if event == WORKTREE_CREATE {
                    return Ok(out);
                }
                last_output = out;
            }
            Ok(None) => {}
            Err(err) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(err);
                }
                failures.push(err);
            }
        }
    }

    if event == WORKTREE_CREATE {
        let detail = if failures.is_empty() {
            "no successful output".to_owned()
        } else {
            failures.join("; ")
        };
        Err(format!("{WORKTREE_CREATE} hook failed: {detail}"))
    } else if !failures.is_empty() {
        Err(format!("{WORKTREE_REMOVE} hook failed: {}", failures.join("; ")))
    } else {
        Ok(last_output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_cmd_hook(event: &str, command: &str, plugin_root: Option<&str>) -> Hook {
        Hook {
            event: event.to_owned(),
            matcher: None,
            command: command.to_owned(),
            http: None,
            plugin_root: plugin_root.map(str::to_owned),
            timeout: Duration::from_secs(30),
        }
    }

    fn test_http_hook(event: &str, url: &str, plugin_root: Option<&str>) -> Hook {
        Hook {
            event: event.to_owned(),
            matcher: None,
            command: String::new(),
            http: Some(HttpHook {
                url: url.to_owned(),
                headers: BTreeMap::new(),
            }),
            plugin_root: plugin_root.map(str::to_owned),
            timeout: Duration::from_secs(30),
        }
    }

    fn test_callback(
        event: &str,
        plugin_root: Option<&str>,
        f: impl Fn(&Value, Instant, &AtomicBool) -> Result<Value> + Send + Sync + 'static,
    ) -> WorktreeCallback {
        WorktreeCallback {
            event: event.to_owned(),
            plugin_root: plugin_root.map(str::to_owned),
            timeout: Duration::from_secs(30),
            handler: Arc::new(f),
        }
    }

    #[test]
    fn managed_only_filters_plugin_hooks_for_both_discovery_and_execution() {
        let mut ext = Extensions::default();
        ext.hooks
            .push(test_cmd_hook(WORKTREE_CREATE, "plugin-cmd", Some("D:/plugins/wt")));
        ext.register_worktree_callback(test_callback(WORKTREE_REMOVE, Some("D:/plugins/wt"), |_, _, _| {
            Ok(json!({}))
        }))
        .expect("register plugin callback");

        assert!(ext.has_worktree_create());
        assert!(ext.has_worktree_remove());

        ext.set_managed_hooks_only(true);
        assert!(!ext.has_worktree_create());
        assert!(!ext.has_worktree_remove());
        assert!(ext.select_worktree_adapters(WORKTREE_CREATE).is_err());
        assert!(ext.select_worktree_adapters(WORKTREE_REMOVE).is_err());

        ext.hooks
            .push(test_http_hook(WORKTREE_CREATE, "https://hooks.example.test/wt", None));
        assert!(ext.has_worktree_create());
        assert_eq!(
            ext.worktree_http_destinations(WORKTREE_CREATE).expect("destinations"),
            vec!["https://hooks.example.test/wt"]
        );
    }

    #[test]
    fn callback_and_http_require_structured_worktree_path_never_raw_text() {
        let mut ext = Extensions::default();
        ext.hooks
            .push(test_http_hook(WORKTREE_CREATE, "https://hooks.example.test/raw", None));
        ext.hooks
            .push(test_http_hook(WORKTREE_CREATE, "https://hooks.example.test/good", None));
        ext.register_worktree_callback(test_callback(WORKTREE_CREATE, None, |_, _, _| {
            Ok(json!({
                "hookSpecificOutput": {
                    "hookEventName": "WorktreeCreate",
                    "worktreePath": "D:/repo/.openclaude/worktrees/from-cb"
                }
            }))
        }))
        .expect("register cb");

        let adapters = ext.select_worktree_adapters(WORKTREE_CREATE).expect("adapters");
        let (input_val, input_bytes, _) =
            prepare_worktree_input(WORKTREE_CREATE, &json!({ "cwd": "D:/repo", "name": "feat" })).expect("input");
        let cancel = AtomicBool::new(false);
        let overall = Instant::now() + Duration::from_secs(30);
        let mut approved = Vec::new();

        let path = run_worktree_adapters(
            WORKTREE_CREATE,
            &adapters,
            &input_val,
            &input_bytes,
            overall,
            &cancel,
            |_, _, _| panic!("no command hook"),
            |url, payload| {
                approved.push((url.to_owned(), payload["name"].as_str().unwrap_or("").to_owned()));
                Ok(())
            },
            |req, _, _| {
                if req.url.ends_with("/raw") {
                    // Raw text must be ignored, never treated as a path.
                    Ok("D:/repo/.openclaude/worktrees/raw-text-ignored".into())
                } else {
                    Ok(json!({
                        "hookSpecificOutput": {
                            "hookEventName": "WorktreeCreate",
                            "worktreePath": "  D:/repo/.openclaude/worktrees/from-http  "
                        }
                    })
                    .to_string())
                }
            },
        )
        .expect("structured http path");

        assert_eq!(path, "D:/repo/.openclaude/worktrees/from-http");
        assert_eq!(
            approved,
            vec![
                ("https://hooks.example.test/raw".to_owned(), "feat".to_owned()),
                ("https://hooks.example.test/good".to_owned(), "feat".to_owned()),
            ]
        );
    }

    #[test]
    fn http_network_blocked_without_explicit_approval() {
        let mut ext = Extensions::default();
        ext.hooks
            .push(test_http_hook(WORKTREE_CREATE, "https://hooks.example.test/wt", None));
        assert!(ext.has_worktree_create());

        let adapters = ext.select_worktree_adapters(WORKTREE_CREATE).expect("adapters");
        let (input_val, input_bytes, _) =
            prepare_worktree_input(WORKTREE_CREATE, &json!({ "cwd": "D:/repo", "name": "feat" })).expect("input");
        let cancel = AtomicBool::new(false);
        let overall = Instant::now() + Duration::from_secs(30);

        let err = run_worktree_adapters(
            WORKTREE_CREATE,
            &adapters,
            &input_val,
            &input_bytes,
            overall,
            &cancel,
            |_, _, _| panic!("no command"),
            |url, _| Err(format!("network denied for {url}")),
            |_, _, _| panic!("transport must not run when approval is denied"),
        )
        .expect_err("denied network must fail without silent fallback");
        assert!(err.contains("network denied"));
    }

    #[test]
    fn mixed_adapters_remove_collects_all_failures_and_respects_cancel() {
        let mut ext = Extensions::default();
        ext.hooks.push(test_cmd_hook(WORKTREE_REMOVE, "cmd-rm", None));
        ext.hooks
            .push(test_http_hook(WORKTREE_REMOVE, "https://hooks.example.test/rm", None));
        ext.register_worktree_callback(test_callback(WORKTREE_REMOVE, None, |_, _, _| {
            Err("cb remove failed".into())
        }))
        .expect("register cb");

        let adapters = ext.select_worktree_adapters(WORKTREE_REMOVE).expect("adapters");
        let (input_val, input_bytes, _) = prepare_worktree_input(
            WORKTREE_REMOVE,
            &json!({ "cwd": "D:/repo", "worktree_path": "D:/repo/.openclaude/worktrees/feat" }),
        )
        .expect("input");
        let cancel = AtomicBool::new(false);
        let overall = Instant::now() + Duration::from_secs(30);

        let err = run_worktree_adapters(
            WORKTREE_REMOVE,
            &adapters,
            &input_val,
            &input_bytes,
            overall,
            &cancel,
            |_, _, _| Err("cmd remove failed".into()),
            |_, _| Ok(()),
            |_, _, _| Ok("ok".into()),
        )
        .expect_err("all remove failures must be reported");
        assert!(err.contains("cmd remove failed"));
        assert!(err.contains("cb remove failed"));

        cancel.store(true, Ordering::Relaxed);
        let cancelled = run_worktree_adapters(
            WORKTREE_REMOVE,
            &adapters,
            &input_val,
            &input_bytes,
            overall,
            &cancel,
            |_, _, _| panic!("cancelled must not run"),
            |_, _| panic!("cancelled must not run"),
            |_, _, _| panic!("cancelled must not run"),
        )
        .expect_err("cancelled must fail");
        assert!(cancelled.contains("cancelled"));
    }

    #[test]
    fn validate_http_request_rejects_bad_urls_credentials_and_control_headers() {
        let ok = HttpHookRequest {
            url: "https://hooks.example.test/worktree".into(),
            headers: BTreeMap::from([("x-hook".into(), "ok".into())]),
            body: b"{}\n".to_vec(),
        };
        assert!(validate_http_request(&ok).is_ok());

        let creds = HttpHookRequest {
            url: "https://user:secret@hooks.example.test/worktree".into(),
            headers: BTreeMap::new(),
            body: b"{}\n".to_vec(),
        };
        let err = validate_http_request(&creds).expect_err("embedded credentials must be rejected");
        assert!(!err.contains("secret"));

        let bad_hdr = HttpHookRequest {
            url: "https://hooks.example.test/worktree".into(),
            headers: BTreeMap::from([("x-bad".into(), "a\r\nb".into())]),
            body: b"{}\n".to_vec(),
        };
        assert!(validate_http_request(&bad_hdr).is_err());

        let host_override = HttpHookRequest {
            url: "https://hooks.example.test/worktree".into(),
            headers: BTreeMap::from([("Host".into(), "evil.example.test".into())]),
            body: b"{}\n".to_vec(),
        };
        assert!(validate_http_request(&host_override).is_err());

        let framing_override = HttpHookRequest {
            url: "https://hooks.example.test/worktree".into(),
            headers: BTreeMap::from([("Transfer-Encoding".into(), "chunked".into())]),
            body: b"{}\n".to_vec(),
        };
        assert!(validate_http_request(&framing_override).is_err());
    }

    #[test]
    fn validate_remove_root_requires_original_workspace_outside_deleted_worktree() {
        let original = Path::new("D:/repo");
        let worktree = Path::new("D:/repo/.openclaude/worktrees/feat");
        assert!(validate_remove_root(original, worktree).is_ok());
        assert!(validate_remove_root(worktree, worktree).is_err());
        assert!(validate_remove_root(Path::new("D:/repo/.openclaude/worktrees/feat/sub"), worktree).is_err());
    }
}
