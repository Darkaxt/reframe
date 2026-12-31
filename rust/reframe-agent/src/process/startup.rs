//! Starts the approved stdio servers side by side, so that one that fails costs only itself (#386 R1, R5, R14).
//! OpenClaude 2fb88b8 src/services/mcp/client.ts connects in batches and keeps failed servers by name.
use super::frame::json::{Json, Watch};
use super::resource_registry::Known;
use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, PoisonError};

/// Also the number of servers started at once, so a stalled one never holds back another.
const MAX_SERVERS: usize = 8;

/// One server whose configuration was checked completely. Nothing starts before all of them are valid.
pub(super) struct Launch {
    pub(super) name: String,
    command: String,
    args: Vec<String>,
}

impl Launch {
    fn parse(name: &str, config: &Value) -> Result<Self> {
        let config = config.as_object().ok_or("expected MCP server configuration object")?;
        if config
            .keys()
            .any(|key| !matches!(key.as_str(), "type" | "command" | "args"))
            || config.get("type").is_some_and(|v| v != "stdio")
        {
            return Err("MCP supports only stdio command/args configuration (no env overrides)".into());
        }
        let command = config
            .get("command")
            .and_then(Value::as_str)
            .ok_or("MCP command required")?;
        if !Path::new(command).is_absolute() && !bare_name(command) {
            return Err(EXECUTABLE_FORM.into());
        }
        let args = match config.get("args") {
            None => Vec::new(),
            Some(args) => args
                .as_array()
                .ok_or("expected MCP args array")?
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned).ok_or("expected MCP argument string"))
                .collect::<std::result::Result<_, _>>()?,
        };
        Ok(Self {
            name: name.to_owned(),
            command: command.to_owned(),
            args,
        })
    }

    fn parse_all(config: &Value) -> Result<Vec<Self>> {
        let Some(servers) = config.get("mcpServers") else {
            return Ok(Vec::new());
        };
        let servers = servers.as_object().ok_or("expected mcpServers object")?;
        if servers.len() > MAX_SERVERS {
            return Err("too many MCP servers".into());
        }
        let mut launches = Vec::new();
        for (name, config) in servers {
            if !tool_component(name) || name.len() > 64 || name.contains("__") {
                return Err("invalid MCP server name".into());
            }
            launches.push(Self::parse(name, config).map_err(|e| format!("MCP {name}: {e}"))?);
        }
        Ok(launches)
    }
}

/// Why one server did not start. `label` is fixed text for the status, `reason` is for the user.
#[derive(Clone)]
pub(super) struct Failure {
    pub(super) label: &'static str,
    pub(super) reason: String,
}

impl Failure {
    /// The process never ran, or nobody waited for it to answer.
    pub(super) fn not_started(reason: impl Into<String>) -> Self {
        Self {
            label: "not_started",
            reason: reason.into(),
        }
    }
}

impl From<RpcError> for Failure {
    fn from(error: RpcError) -> Self {
        let label = match &error {
            error if error.needs_auth() => "authorization_required",
            RpcError::Cancelled => "cancelled",
            RpcError::Timeout => "timeout",
            RpcError::Disconnected(_) => "disconnected",
            RpcError::MalformedFrame(_) | RpcError::Invalid(_) => "protocol",
            RpcError::Storage(_) => "storage",
            RpcError::Oversized(_) => "limit_exceeded",
            RpcError::JsonRpc { .. } => "json_rpc",
        };
        let reason = match error {
            // This is kept for the status, so without the text of the server.
            RpcError::JsonRpc { code, .. } if code != 401 => format!("MCP JSON-RPC error ({code})"),
            error => error.into_string(),
        };
        Self { label, reason }
    }
}

type Connected = std::result::Result<(Server, Vec<Tool>), Failure>;

/// Every configured server in its configured order. `servers` and `registry` have the same length.
#[derive(Default)]
pub(super) struct Started {
    servers: Vec<Option<Server>>,
    registry: Vec<Known>,
    tools: Vec<Tool>,
}

impl Started {
    /// For a startup that was given up.
    pub(super) fn none(names: Vec<String>, reason: &str) -> Self {
        let mut started = Self::default();
        for name in names {
            started.push(&name, Err(Failure::not_started(reason)));
        }
        started
    }

    fn push(&mut self, name: &str, result: Connected) {
        let result = result.and_then(|(server, tools)| {
            if self.tools.len() + tools.len() > MAX_TOOLS {
                return Err(RpcError::Oversized(format!("more than {MAX_TOOLS} MCP tools in total")).into());
            }
            Ok((server, tools))
        });
        match result {
            Ok((server, tools)) => {
                self.registry.push(Known::new(&server));
                self.servers.push(Some(server));
                self.tools.extend(tools);
            }
            Err(failure) => {
                self.registry.push(Known::failed(name, failure));
                self.servers.push(None);
            }
        }
    }
}

fn connect(root: &Workspace, launch: &Launch, slot: usize, limit: Duration, cancel: &AtomicBool) -> Connected {
    let until = Instant::now() + limit;
    let mut server = Server::launch(root, launch, until, cancel)?;
    let tools = server.discover(slot, MAX_TOOLS, until, cancel)?;
    Ok((server, tools))
}

/// Starts each server once. `limit` counts for each from its own start. Only a cancellation is an error, and it stops
/// all of them.
pub(super) fn start(root: &Workspace, launches: &[Launch], limit: Duration, cancel: &AtomicBool) -> Result<Started> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::new());
    let work = || loop {
        let slot = next.fetch_add(1, Ordering::Relaxed);
        let Some(launch) = launches.get(slot) else {
            break;
        };
        let result = connect(root, launch, slot, limit, cancel);
        done.lock().unwrap_or_else(PoisonError::into_inner).push((slot, result));
    };
    thread::scope(|scope| {
        for _ in 1..launches.len() {
            // This thread also takes servers, so a failed spawn only reduces parallelism.
            let _ = thread::Builder::new()
                .name("agent-mcp-startup".into())
                .spawn_scoped(scope, work);
        }
        work();
    });
    if cancel.load(Ordering::Acquire) {
        return Err("process cancelled".into());
    }
    let mut done = done.into_inner().unwrap_or_else(PoisonError::into_inner);
    done.sort_by_key(|(slot, _)| *slot);
    let mut started = Started::default();
    for (slot, result) in done {
        started.push(&launches[slot].name, result);
    }
    Ok(started)
}

impl Server {
    /// Runs the process and completes `initialize`. Dropping the result ends the process.
    fn launch(
        root: &Workspace,
        launch: &Launch,
        until: Instant,
        cancel: &AtomicBool,
    ) -> std::result::Result<Self, Failure> {
        rpc_checkpoint(cancel, until)?;
        let exe = root.find(&launch.command).map_err(Failure::not_started)?;
        let mut cmd = command(root, drive_path(&exe).unwrap_or(&exe)).map_err(Failure::not_started)?;
        cmd.args(&launch.args);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = OwnedChild::spawn(&mut cmd).map_err(|e| Failure::not_started(io_error(e)))?;
        let (writer, write_errors) = write_pipe(child.0.stdin.take().expect("piped stdin"));
        let frames = frame::read_frames(child.0.stdout.take().expect("piped stdout"));
        let mut server = Self {
            name: launch.name.clone(),
            dirty: false,
            resource_changes: 0,
            watch_tools: false,
            prompts: false,
            resources: false,
            tools: false,
            _child: child,
            writer,
            write_errors,
            frames,
            id: 0,
        };
        server.initialize(until, cancel)?;
        Ok(server)
    }

    fn initialize(&mut self, until: Instant, cancel: &AtomicBool) -> std::result::Result<(), RpcError> {
        let client = json!({"name":"reframe-agent","version":env!("CARGO_PKG_VERSION")});
        let params = json!({"protocolVersion":"2025-03-26","clientInfo":client,"capabilities":{}});
        let result = self.request_rpc("initialize", params, until, cancel)?;
        let watch = Watch {
            cancel,
            until: Some(until),
        };
        // Only these fields: server information may embed icons of any size.
        let [version, capabilities] = result.fields(["protocolVersion", "capabilities"], watch)?;
        let version = version.and_then(|version| version.text()?.within(64).ok());
        let [prompts, resources, tools] = match capabilities {
            Some(capabilities) => capabilities.fields(["prompts", "resources", "tools"], watch)?,
            None => [None, None, None],
        };
        match version.as_deref() {
            Some("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25") => {}
            _ => return Err(RpcError::Invalid("unsupported MCP protocol version".into())),
        }
        self.prompts = prompts.is_some_and(|prompts| prompts.is_object());
        self.resources = resources.is_some_and(|resources| resources.is_object());
        if let Some(tools) = tools.filter(Json::is_object) {
            let [changes] = tools.fields(["listChanged"], watch)?;
            self.tools = true;
            self.watch_tools = changes.and_then(|changes| changes.boolean()) == Some(true);
        }
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        self.send_rpc(&ready, until, cancel)
    }
}

impl Extensions {
    /// Starts the servers and waits for them. If none started, the next operation or turn reports it once.
    #[cfg(test)]
    pub fn open(root: &Path, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        Self::open_at(root_path(root)?, config, cancel)
    }

    pub(crate) fn open_at(root: Workspace, config: &Value, cancel: &AtomicBool) -> Result<Self> {
        let (mut ext, launches) = Self::configured(root, config)?;
        if !launches.is_empty() {
            let started = start(&ext.root, &launches, RPC_TIMEOUT, cancel)?;
            ext.startup_error = ext.install(started).err();
        }
        Ok(ext)
    }

    /// Hooks and servers of a completely valid configuration. Starts nothing.
    pub(super) fn configured(root: Workspace, config: &Value) -> Result<(Self, Vec<Launch>)> {
        if !config.is_object() && !config.is_null() {
            return Err("expected extension configuration object".into());
        }
        let ext = Self {
            root,
            hooks: hook_list(config)?,
            managed_hooks_only: config["allowManagedHooksOnly"] == true,
            generation: resource_registry::next_generation(),
            ..Self::default()
        };
        Ok((ext, Launch::parse_all(config)?))
    }

    /// Takes over a finished startup, also one with failures. The error says that no server at all is running.
    pub(super) fn install(&mut self, started: Started) -> Result<()> {
        self.servers = started.servers;
        self.registry = started.registry;
        self.tools = started.tools;
        self.generation = resource_registry::next_generation();
        self.clear_resource_selection();
        if self.registry.is_empty() || self.servers.iter().any(Option::is_some) {
            return Ok(());
        }
        let failed = self.failed_starts();
        let failed: Vec<_> = failed
            .map(|(name, failure)| format!("MCP {name}: {}", failure.reason))
            .collect();
        Err(failed.join("; "))
    }

    fn failed_starts(&self) -> impl Iterator<Item = (&str, &Failure)> {
        let known = self.registry.iter();
        known.filter_map(|known| Some((known.name.as_str(), known.failure.as_ref()?)))
    }

    /// For the model, whose search result would otherwise look complete.
    pub(crate) fn startup_note(&self) -> Option<String> {
        let failed: Vec<_> = self
            .failed_starts()
            .map(|(name, failure)| format!("{name} ({})", failure.label))
            .collect();
        (!failed.is_empty()).then(|| {
            format!(
                "Incomplete: approved MCP servers that did not start: {}. Their tools and resources are missing, and they are not restarted automatically.",
                failed.join(", ")
            )
        })
    }

    /// `incomplete` means that some servers started and others did not.
    pub(super) fn startup_state(&self) -> &'static str {
        if self.pending.is_some() {
            return "connecting";
        }
        match self.failed_starts().count() {
            0 => "ready",
            failed if failed == self.registry.len() => "failed",
            _ => "incomplete",
        }
    }
}

#[cfg(test)]
mod tests;
