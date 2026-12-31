//! Explicit background launches, adapted from Twigpine/OpenClaude 2fb88b8
//! src/tasks/LocalShellTask/LocalShellTask.tsx. One registry per open instance.
use super::*;
pub(crate) mod stream;
pub(crate) mod tools;
use std::{
    collections::VecDeque,
    fs::File,
    sync::{Arc, Mutex},
};

pub(crate) fn arguments(prompt: &str) -> Option<&str> {
    prompt
        .trim()
        .strip_prefix("/jobs")
        .filter(|s| s.is_empty() || s.starts_with(' '))
}

pub(crate) fn enabled() -> bool {
    !std::env::var("OPENCLAUDE_DISABLE_BACKGROUND_TASKS")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

pub(crate) fn requested(input: &Value) -> Result<bool> {
    match input.get("run_in_background") {
        None | Some(Value::Null | Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true)) if enabled() => Ok(true),
        Some(Value::Bool(true)) => Err("Background commands disabled; nothing started".into()),
        _ => Err("Expected boolean run_in_background".into()),
    }
}

#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<Registry>>, stream::Queue);
#[derive(Default)]
struct Registry {
    closed: bool,
    jobs: VecDeque<Arc<Job>>,
}
struct Job {
    id: String,
    tool: String,
    command: String,
    start: Instant,
    limit: Option<Duration>,
    cwd: Option<PathBuf>,
    state: Arc<State>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}
#[derive(Default)]
struct State {
    stream: Option<Arc<stream::Stream>>,
    cancel: AtomicBool,
    result: Mutex<Option<(Duration, Result<()>)>>,
    changed: std::sync::Condvar,
    exit_code: std::sync::OnceLock<i32>,
    out: Arc<Mutex<Tail>>,
    err: Arc<Mutex<Tail>>,
}
#[derive(Default)]
struct Tail {
    bytes: VecDeque<u8>,
    truncated: bool,
}
impl Tail {
    fn append(&mut self, data: &[u8]) {
        let excess = (self.bytes.len() + data.len()).saturating_sub(30 * 1024);
        if excess > 0 {
            self.bytes.drain(..excess);
            self.truncated = true;
        }
        self.bytes.extend(data);
    }
    fn text(&self, live: bool) -> String {
        let bytes: Vec<_> = self.bytes.iter().copied().collect();
        let mut raw = bytes.as_slice();
        if self.truncated {
            // A valid scalar loses at most three continuation bytes at the front.
            let skip = raw.iter().take(3).take_while(|&&b| b & 0xc0 == 0x80).count();
            raw = &raw[skip..];
        }
        if live {
            // Inspect just the final scalar, even if earlier bytes are invalid.
            let start = raw.len().saturating_sub(3);
            if let Some(i) = raw[start..].iter().rposition(|b| b & 0xc0 != 0x80) {
                if std::str::from_utf8(&raw[start + i..]).is_err_and(|e| e.error_len().is_none()) {
                    raw = &raw[..start + i];
                }
            }
        }
        let text = String::from_utf8_lossy(raw);
        // Bound the UTF-8 reply even for arbitrary binary output.
        let offset = text.ceil_char_boundary(text.len().saturating_sub(30 * 1024));
        let marker = if self.truncated || offset != 0 {
            "[earlier bytes omitted]\n"
        } else {
            ""
        };
        format!("{marker}{}", &text[offset..])
    }
}
fn drain(
    mut pipe: impl Read + Send + 'static,
    tail: Arc<Mutex<Tail>>,
    stream: Option<Arc<stream::Stream>>,
) -> Result<thread::JoinHandle<Result<()>>> {
    thread::Builder::new()
        .name("agent-tail".into())
        .spawn(move || {
            let mut buf = [0; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => return Ok(()),
                    Ok(n) => {
                        tail.lock().unwrap().append(&buf[..n]);
                        if let Some(stream) = &stream {
                            stream.push(&buf[..n]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(io_error(e)),
                }
            }
        })
        .map_err(io_error)
}
fn natural_exit(state: &State, exit: std::process::ExitStatus) -> Result<()> {
    if let Some(code) = exit.code() {
        let _ = state.exit_code.set(code);
    }
    if exit.success() {
        Ok(())
    } else {
        Err(format!("process exited with {exit}"))
    }
}
fn monitor(mut child: OwnedChild, state: &State, until: Option<Instant>) -> Result<()> {
    let out = drain(child.0.stdout.take().unwrap(), state.out.clone(), state.stream.clone())?;
    let err = drain(child.0.stderr.take().unwrap(), state.err.clone(), None)?;
    let mut next = Instant::now() + Duration::from_secs(1);
    // A natural exit can win even after the last live poll. Confirm termination
    // against the root handle and our job exit code, not just an empty tree.
    const STOP_CODE: u32 = 0xE0520001;
    let result = loop {
        match child.0.try_wait() {
            Ok(Some(exit)) => break natural_exit(state, exit),
            Err(e) => break Err(io_error(e)),
            Ok(None) => {}
        }
        let remaining = until.map_or(TICK, |time| time.saturating_duration_since(Instant::now()));
        let cancelled = state.cancel.load(Ordering::Acquire);
        if cancelled || remaining.is_zero() {
            let terminated = child.terminate_tree(STOP_CODE).map_err(io_error)?;
            let exit = child.0.wait().map_err(io_error)?;
            if terminated && exit.code() == Some(STOP_CODE as i32) {
                let reason = if cancelled {
                    "process cancelled"
                } else {
                    "process deadline exceeded"
                };
                break Err(reason.into());
            }
            break natural_exit(state, exit);
        }
        if let Some(stream) = &state.stream {
            if Instant::now() >= next {
                stream.send(stream.stage(false, None));
                next = Instant::now() + Duration::from_secs(1);
                continue;
            }
        }
        thread::sleep(TICK.min(remaining));
    };
    // Close all writers, including grandchildren, before waiting for EOF.
    child.settle().map_err(io_error)?;
    drop(child);
    for reader in [out, err] {
        reader.join().map_err(|_| "Output reader failed")??;
    }
    result
}
fn status(result: &Result<()>) -> &'static str {
    match result {
        Ok(()) => "completed",
        Err(e) if e == "process cancelled" => "cancelled",
        Err(e) if e == "process deadline exceeded" => "timed out",
        Err(_) => "failed",
    }
}
pub(super) fn deadline(limit: Option<Duration>) -> String {
    limit.map_or_else(|| "no time limit".to_owned(), |d| format!("limit {} ms", d.as_millis()))
}
impl Job {
    fn join(&self) {
        let mut guard = self.worker.lock().unwrap();
        if let Some(worker) = guard.take() {
            if worker.join().is_err() {
                *self.state.result.lock().unwrap() =
                    Some((self.start.elapsed(), Err("Supervisor failed; inspect effects".into())));
            }
        }
    }
    fn finished(&self) -> bool {
        self.state.result.lock().unwrap().is_some()
    }
    fn show(&self, detail: bool) -> String {
        let result = self.state.result.lock().unwrap().clone();
        let (elapsed, label) = result
            .as_ref()
            .map_or_else(|| (self.start.elapsed(), "running"), |(t, r)| (*t, status(r)));
        let mut text = format!(
            "{} {} {} ({}s, {}) {}",
            self.id,
            self.tool,
            label,
            elapsed.as_secs(),
            deadline(self.limit),
            self.command
        );
        if detail {
            let live = result.is_none();
            if let Some((_, Err(e))) = result {
                text.push('\n');
                text.push_str(&e);
            }
            let out = self.state.out.lock().unwrap().text(live);
            let err = self.state.err.lock().unwrap().text(live);
            if !out.is_empty() {
                text.push('\n');
                text.push_str(&redact::tail(&out, 30 * 1024));
            }
            if !err.is_empty() {
                text.push_str("\n[stderr]\n");
                text.push_str(&redact::tail(&err, 30 * 1024));
            }
        }
        text
    }
}
fn stop_all(jobs: VecDeque<Arc<Job>>) {
    for job in &jobs {
        job.state.cancel.store(true, Ordering::Release);
    }
    for job in jobs {
        job.join();
    }
}
impl Drop for Registry {
    fn drop(&mut self) {
        stop_all(std::mem::take(&mut self.jobs));
    }
}
impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn close(&self) {
        let jobs = {
            let mut registry = self.lock();
            registry.closed = true;
            std::mem::take(&mut registry.jobs)
        };
        stop_all(jobs);
        self.1.close();
    }
    pub(crate) fn occupied(&self) -> bool {
        !self.lock().jobs.is_empty()
    }
    /// Running commands started in `root` or below. An unknown directory counts.
    pub(crate) fn running_in(&self, root: &Path) -> Vec<String> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
        self.lock()
            .jobs
            .iter()
            .filter(|j| !j.finished() && j.cwd.as_ref().is_none_or(|cwd| inside(cwd, &root)))
            .map(|j| j.id.clone())
            .collect()
    }
    /// `lease` holds the conversation and, in a worktree, its checkout until the command ends.
    pub(crate) fn launch(
        &self,
        mut cmd: Command,
        tool: &str,
        request: (&Value, Option<Duration>),
        turn: &AtomicBool,
        lease: (Arc<File>, Option<Arc<crate::worktree::Lease>>),
        notify: crate::JobNotice,
    ) -> Result<String> {
        let (input, limit) = request;
        let mut registry = self.lock();
        if registry.closed {
            return Err("Background owner closed".into());
        }
        let jobs = &mut registry.jobs;
        if jobs.iter().filter(|j| !j.finished()).count() >= 4 {
            return Err("Four background commands already running; use /jobs".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        let label = format!("{id} {tool}");
        let command = if tool == "Monitor" && !input["description"].as_str().unwrap_or_default().is_empty() {
            input["description"].as_str().unwrap_or_default().to_owned()
        } else if tool == "Exec" {
            format!("{} {}", input["executable"].as_str().unwrap_or_default(), input["args"])
        } else {
            input["command"].as_str().unwrap_or_default().to_owned()
        };
        let mut line = String::new();
        for ch in redact::output(&command).chars() {
            match ch {
                '\n' | '\r' | '\t' => line.push(' '),
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                    line.push_str(&format!("\\u{:04X}", ch as u32))
                }
                c if c.is_control() => line.push_str(&format!("\\u{:04X}", c as u32)),
                c => line.push(c),
            }
            if line.len() > 240 {
                break;
            }
        }
        let command = line;
        let command = if command.len() > 240 {
            format!("{}…", &command[..command.floor_char_boundary(240)])
        } else {
            command
        };
        let stream =
            (tool == "Monitor").then(|| Arc::new(stream::Stream::new(id.clone(), notify.clone(), self.1.clone())));
        let state = Arc::new(State {
            stream,
            ..State::default()
        });
        let active = state.clone();
        let start = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<OwnedChild>(1);
        let worker = thread::Builder::new()
            .name("agent-command".into())
            .spawn(move || {
                let Ok(child) = rx.recv() else { return };
                let result = monitor(child, &active, limit.map(|d| start + d));
                drop(lease);
                let message = if active.stream.is_some() {
                    let outcome = match status(&result) {
                        "completed" => "stream ended".to_owned(),
                        "cancelled" => "stopped".to_owned(),
                        "timed out" => "timed out".to_owned(),
                        _ => active.exit_code.get().map_or_else(
                            || "script failed".to_owned(),
                            |code| format!("script failed (exit {code})"),
                        ),
                    };
                    format!("{label}: {outcome}")
                } else {
                    format!("Background {label}: {}", status(&result))
                };
                // A woken TaskOutput request must see the final data and end together.
                let batch = match &active.stream {
                    Some(stream) => stream.stage(false, Some(message)),
                    None => vec![(message, true)],
                };
                *active.result.lock().unwrap() = Some((start.elapsed(), result));
                active.changed.notify_all();
                for (text, terminal) in batch {
                    notify(text, terminal);
                }
            })
            .map_err(io_error)?;
        let cwd = cmd.get_current_dir().and_then(|p| p.canonicalize().ok());
        cmd.stdin(Stdio::null());
        if turn.load(Ordering::Acquire) {
            return Err("process cancelled".into());
        }
        let child = OwnedChild::spawn(&mut cmd).map_err(io_error)?;
        tx.send(child)
            .map_err(|_| "Supervisor lost after launch; inspect effects, do not repeat")?;
        if jobs.len() == 16 {
            let oldest = jobs.iter().position(|j| j.finished()).expect("finished job");
            jobs.remove(oldest);
        }
        jobs.push_back(Arc::new(Job {
            id: id.clone(),
            tool: tool.into(),
            command,
            start,
            limit,
            cwd,
            state,
            worker: Mutex::new(Some(worker)),
        }));
        Ok(id)
    }
    pub fn control(&self, args: &str) -> Result<String> {
        // Never hold the registry or output lock across a join.
        let jobs = self.lock().jobs.clone();
        let args = args.split_whitespace().take(3).collect::<Vec<_>>();
        let (id, stop) = match args.as_slice() {
            [] if jobs.is_empty() => return Ok("No background commands in this open session".into()),
            [] => return Ok(jobs.iter().map(|j| j.show(false)).collect::<Vec<_>>().join("\n")),
            [id] => (*id, false),
            ["stop", id] => (*id, true),
            _ => return Err("Use /jobs, /jobs ID or /jobs stop ID".into()),
        };
        let job = jobs.iter().find(|j| j.id == id).ok_or(
            "Unknown background job in this open session; jobs end when their chat closes or the host restarts",
        )?;
        if stop {
            job.state.cancel.store(true, Ordering::Release);
            job.join();
        }
        Ok(job.show(true))
    }
}

#[cfg(test)]
mod tests;
