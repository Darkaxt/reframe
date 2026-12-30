//! The `quota`, `clients`, `launch`, `state`, `overview`, `cleanup`, `wsl` and `history` services (the last three in
//! jobs.rs) (docs/ptyhost-protocol.md, "Services"): what
//! reframe-services reads (and, for `state`, writes), asked by reframe when it needs it (the host keeps no timers for
//! them). Each request runs on a thread of its own, at most MAX_IN_FLIGHT at a time and MAX_WAITING more queued
//! (beyond, `busy`): a Codex quota read can take seconds, a client's hash too. `state` has a queue of its own, so that
//! saving never waits for those.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use reframe_services::adoption::{adopted_client, Hashes};
use reframe_services::state::{StateError, StateFiles};
use reframe_services::{launch, quota, spawn_plan, usage, usage_feed};
use reframe_transcripts::overview::{self, Config as OverviewConfig, Home, OffsetFn, Overview};
use reframe_transcripts::usage_ledger::{now_unix_ms, now_unix_sec, LedgerConfig, UsageLedger};
use serde_json::{json, Value};

use crate::jobs::Jobs;
use crate::limit::Limit;
use crate::quota_usage;
use crate::running::{self, Running};
use crate::transcripts::{SvcError, Work};

/// The services and the version of each the welcome advertises.
pub const SERVICES: [(&str, u32); 10] = [
    ("quota", 1),
    ("clients", 1),
    ("launch", 5),
    ("state", 1),
    ("overview", 2),
    ("cleanup", 2),
    ("wsl", 2),
    ("history", 1),
    ("commits", 1),
    (running::SERVICE, 1),
];
const MAX_IN_FLIGHT: usize = 8;
const MAX_WAITING: usize = 64;

pub fn serves(service: &str) -> bool {
    SERVICES.iter().any(|(name, _)| *name == service)
}

pub struct Services {
    hashes: Arc<Hashes>,
    state: Arc<StateFiles>,
    reads: Limit,
    saves: Limit,
    /// The Overview's activity index: its worker thread runs in background mode from the first `configure` on.
    overview: Overview,
    /// Per-hour, per-thread, per-model quota usage ledger (U1–U10).
    usage_ledger: UsageLedger,
    /// `cleanup`, `wsl` and `history` (jobs.rs).
    jobs: Jobs,
    /// The profile's quota.json (reframe_services::usage).
    quota_file: PathBuf,
    /// What the threads keep running; none in a host that follows no hooks (tests).
    pub running: Option<Running>,
}

fn bad(message: impl Into<String>) -> SvcError {
    SvcError {
        code: "bad-params",
        message: message.into(),
    }
}

fn text(params: &Value, key: &str) -> Result<String, SvcError> {
    match params.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(bad(format!("{key} is required"))),
    }
}

impl Services {
    pub fn new(quota_file: PathBuf) -> Self {
        let profile_dir = quota_file.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
        Self {
            hashes: Arc::new(Hashes::default()),
            state: Arc::new(StateFiles::default()),
            reads: Limit::new("services", MAX_IN_FLIGHT, MAX_WAITING),
            // One at a time, in the order asked (StateFiles takes them one at a time anyway).
            saves: Limit::new("state", 1, MAX_WAITING),
            overview: Overview::new(Box::new(OffsetFn(reframe_conpty::local_offset_minutes)), || {
                reframe_conpty::background_thread();
            }),
            usage_ledger: quota_usage::new_ledger(profile_dir, quota_file.clone()),
            jobs: Jobs::default(),
            quota_file,
            running: None,
        }
    }

    /// Whether any session is busy: the Overview indexer waits while one is.
    pub fn set_busy(&self, busy: bool) {
        self.overview.set_busy(busy);
    }

    /// Queues a non-blocking usage ledger refresh for one thread (U5).
    pub fn refresh_session(&self, conversation_id: String) {
        self.usage_ledger.refresh_session(conversation_id);
    }

    /// Starts a request's work, which answers through `answer`.
    pub fn request(
        &self,
        service: &str,
        method: &str,
        params: &Value,
        answer: impl FnOnce(Result<Value, SvcError>) + Send + 'static,
    ) -> Result<(), SvcError> {
        let hashes = self.hashes.clone();
        let work: Work = match (service, method) {
            // Reframe's own quota monitor (usage.rs): its readings, with Codex read again when due. Older shells' params
            // (localAppData, timeoutMs) are passed over.
            ("quota", "codex") => {
                let file = self.quota_file.clone();
                Box::new(move || {
                    let mut usage = usage::quota(&file, Some(Path::new(usage::COORDINATOR_INBOX)), &usage::now, || {
                        usage::read_codex(usage::CODEX_TIMEOUT)
                    });
                    // LLM Coordinator's reset and news feed per provider (usage_feed.rs), shown under the quota;
                    // read again in the background, so this answer never waits for its client.
                    usage["feed"] = usage_feed::kept(&file.with_file_name(usage_feed::FILE), usage::now());
                    let error = [&usage["codexError"], &usage["storeError"]]
                        .into_iter()
                        .find(|e| e.is_string())
                        .cloned()
                        .unwrap_or(Value::Null);
                    Ok(json!({ "usage": usage, "error": error }))
                })
            }
            ("quota", "statusLine") => {
                let home = text(params, "claudeHome")?;
                Box::new(move || Ok(json!(quota::user_has_status_line(&home))))
            }
            ("clients", "adopted") => {
                let record = text(params, "record")?;
                let provider = text(params, "provider")?;
                Box::new(move || Ok(adopted_client(&hashes, &record, &provider).to_json()))
            }
            ("launch", "evaluate") => {
                let file = text(params, "file")?;
                Box::new(move || Ok(launch::evaluate(&hashes, &file)))
            }
            ("launch", "spawnPlan") => {
                let mut input = params.clone();
                // launch 3: the host itself relays an Anthropic session's status line to the user's own; launch 4: it also tags
                // what a session sends another thread (msgtag.rs); launch 5: it gives sessions its thread tools (threads.rs).
                if let (Some(object), Ok(exe)) = (input.as_object_mut(), std::env::current_exe()) {
                    object.entry("statusLineRelay").or_insert(json!(exe.to_string_lossy()));
                }
                Box::new(move || {
                    // An adoption record given instead of its answer is read here, as clients.adopted reads it.
                    // A Gemini thread runs agy, which has no adopted client.
                    let gemini = input["session"]["launch"]["provider"].as_str() == Some("gemini");
                    if input.is_object() && !gemini && input.get("adopted").is_none_or(Value::is_null) {
                        if let Some(record) = input.get("adoption").and_then(Value::as_str).filter(|r| !r.is_empty()) {
                            let provider = input["session"]["launch"]["provider"]
                                .as_str()
                                .unwrap_or("chatgpt")
                                .to_owned();
                            let adopted = adopted_client(&hashes, record, &provider).to_json();
                            input["adopted"] = adopted;
                        }
                    }
                    spawn_plan::spawn_plan(&input, &spawn_plan::RealFs).map_err(bad)
                })
            }
            ("state", "read") => {
                let file = text(params, "file")?;
                let state = self.state.clone();
                Box::new(move || {
                    let (revision, content) = state.read(Path::new(&file)).map_err(state_error)?;
                    Ok(json!({ "revision": revision, "content": content }))
                })
            }
            ("state", "write") => {
                let file = text(params, "file")?;
                let content = match params.get("content") {
                    Some(Value::String(s)) => s.clone(),
                    _ => return Err(bad("content must be a string")),
                };
                let revision = params
                    .get("revision")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| bad("revision must be a number"))?;
                let backup = match params.get("backup") {
                    Some(Value::Bool(b)) => *b,
                    _ => return Err(bad("backup must be true or false")),
                };
                let state = self.state.clone();
                Box::new(move || {
                    let revision = state
                        .write(Path::new(&file), &content, revision, backup)
                        .map_err(state_error)?;
                    Ok(json!({ "revision": revision }))
                })
            }
            ("commits", "share") => {
                let profile = self.quota_file.parent().unwrap_or(Path::new(".")).to_path_buf();
                Box::new(move || {
                    crate::commits::share(&profile, now_unix_sec()).map_err(|e| SvcError {
                        code: "io",
                        message: e.to_string(),
                    })
                })
            }
            (running::SERVICE, "list") => {
                let running = self.running.clone();
                Box::new(move || Ok(running.map_or_else(|| json!({ "sessions": [] }), |running| running.list())))
            }
            ("overview", method) => self.overview_work(method, params)?,
            (service, method) if crate::jobs::serves(service) => self.jobs.work(service, method, params)?,
            _ => {
                return Err(SvcError {
                    code: "unknown-method",
                    message: format!("{service}.{method}"),
                })
            }
        };
        let limit = if service == "state" { &self.saves } else { &self.reads };
        limit.run(service, move || {
            let outcome = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
                Err(SvcError {
                    code: "io",
                    message: crate::host::panic_text(&panic),
                })
            });
            answer(outcome);
        })?;
        Ok(())
    }

    /// Selects the worker closure for `overview.*` requests (split from `request`, #894).
    fn overview_work(&self, method: &str, params: &Value) -> Result<Work, SvcError> {
        match method {
            "configure" => {
                let config = overview_config(params)?;
                let index = self.overview.clone();
                let ledger = self.usage_ledger.clone();
                let ledger_cfg = LedgerConfig {
                    agy_home: quota_usage::resolve_agy_home(&config.homes),
                    homes: config.homes.clone(),
                };
                Ok(Box::new(move || {
                    ledger.configure(ledger_cfg);
                    Ok(json!(index.configure(config)))
                }))
            }
            "usage" => {
                let hours = quota_usage::parse_hours(params).map_err(bad)?;
                let ledger = self.usage_ledger.clone();
                let quota_file = self.quota_file.clone();
                let profile_dir = quota_file.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
                Ok(Box::new(move || {
                    let readings = quota_usage::load_quota_readings(&quota_file);
                    let threads = quota_usage::load_threads(&profile_dir);
                    Ok(ledger.query_usage(hours, &readings, &threads, now_unix_sec()))
                }))
            }
            "capture" => {
                let session_id = text(params, "sessionId")?;
                let ledger = self.usage_ledger.clone();
                let quota_file = self.quota_file.clone();
                let profile_dir = quota_file.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
                Ok(Box::new(move || {
                    let readings = quota_usage::load_quota_readings(&quota_file);
                    let threads = quota_usage::load_threads(&profile_dir);
                    let saved = ledger
                        .capture_session(&session_id, &readings, &threads, now_unix_ms())
                        .map_err(|e| SvcError {
                            code: "io",
                            message: e.to_string(),
                        })?;
                    Ok(json!({ "saved": saved }))
                }))
            }
            "summary" | "threads" | "breakdown" | "timeline" | "status" => {
                let index = self.overview.clone();
                let params = params.clone();
                let method = method.to_owned();
                Ok(Box::new(move || {
                    let today = index.today();
                    let outcome = match method.as_str() {
                        "summary" => index.query(|c| overview::summary(c, &params, &today)),
                        "threads" => index.query(|c| overview::threads(c, &params)),
                        "breakdown" => index.query(|c| overview::breakdown(c, &params, &today)),
                        "timeline" => index.query(overview::timeline),
                        _ => Ok(json!(index.status())),
                    };
                    outcome.map_err(bad)
                }))
            }
            _ => Err(SvcError {
                code: "unknown-method",
                message: format!("overview.{method}"),
            }),
        }
    }
}

/// `overview.configure { cache, homes: [{ provider, home }] }`.
fn overview_config(params: &Value) -> Result<OverviewConfig, SvcError> {
    let cache_file = PathBuf::from(text(params, "cache")?);
    if !cache_file.is_absolute() {
        return Err(bad("cache must be an absolute path"));
    }
    let homes = params
        .get("homes")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("homes must be a list"))?
        .iter()
        .map(|home| {
            Ok(Home {
                provider: text(home, "provider")?,
                home: PathBuf::from(text(home, "home")?),
            })
        })
        .collect::<Result<Vec<_>, SvcError>>()?;
    Ok(OverviewConfig { cache_file, homes })
}

fn state_error(error: StateError) -> SvcError {
    match error {
        StateError::Conflict(message) => SvcError {
            code: "conflict",
            message,
        },
        StateError::Io(message) => SvcError { code: "io", message },
    }
}
