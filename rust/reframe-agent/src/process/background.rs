//! Explicit background launches, adapted from Twigpine/OpenClaude 2fb88b8
//! src/tasks/LocalShellTask/LocalShellTask.tsx. One registry per open instance.
use super::*;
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
pub(crate) struct Jobs(Arc<Mutex<Registry>>);
#[derive(Default)]
struct Registry {
    closed: bool,
    jobs: VecDeque<Job>,
}
struct Job {
    id: String,
    tool: String,
    cancel: Arc<AtomicBool>,
    ready: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Result<String>>>,
    result: Option<Result<String>>,
}

impl Job {
    fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.result = Some(
                worker
                    .join()
                    .unwrap_or_else(|_| Err("Supervisor panicked; inspect effects".into())),
            );
        }
    }
    fn show(&mut self, detail: bool) -> String {
        if self.ready.load(Ordering::Acquire) || self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            self.join();
        }
        let mut text = format!("{} {} ", self.id, self.tool);
        if let Some(result) = &self.result {
            text.push_str(status(result));
            if detail {
                text.push('\n');
                let output = match result {
                    Ok(s) | Err(s) => s,
                };
                text.push_str(output);
            }
        } else {
            text.push_str("running");
        }
        text
    }
}
fn status(result: &Result<String>) -> &'static str {
    match result {
        Ok(_) => "completed",
        Err(e) if e == "process cancelled" => "cancelled",
        Err(e) if e == "process deadline exceeded" => "timed out",
        Err(_) => "failed",
    }
}
impl Registry {
    fn close(&mut self) {
        self.closed = true;
        for job in &self.jobs {
            job.cancel.store(true, Ordering::Release);
        }
        for job in &mut self.jobs {
            job.join();
        }
        self.jobs.clear();
    }
}
impl Drop for Registry {
    fn drop(&mut self) {
        self.close();
    }
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn close(&self) {
        self.lock().close();
    }
    pub(crate) fn occupied(&self) -> bool {
        !self.lock().jobs.is_empty()
    }

    pub(crate) fn launch(
        &self,
        mut cmd: Command,
        tool: &str,
        until: Instant,
        turn: &AtomicBool,
        lease: Arc<File>,
        notify: Box<dyn FnOnce(String) + Send>,
    ) -> Result<String> {
        let mut registry = self.lock();
        if registry.closed {
            return Err("Background owner closed".into());
        }
        let jobs = &mut registry.jobs;
        for job in jobs.iter_mut() {
            if job.worker.as_ref().is_some_and(|w| w.is_finished()) {
                job.join();
            }
        }
        if jobs.iter().filter(|j| j.worker.is_some()).count() >= 4 {
            return Err("Four background commands already running; use /jobs".into());
        }
        if jobs.len() == 16 {
            let oldest = jobs.iter().position(|j| j.result.is_some()).expect("finished job");
            jobs.remove(oldest);
        }
        let id = uuid::Uuid::new_v4().to_string();
        let label = format!("{id} {tool}");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let ready = Arc::new(AtomicBool::new(false));
        let done = ready.clone();
        // Start the supervisor first. A failed supervisor launch cannot start a command.
        let (tx, rx) = mpsc::sync_channel::<OwnedChild>(1);
        let worker = thread::Builder::new()
            .name("agent-command".into())
            .spawn(move || {
                let child = rx.recv().map_err(|_| "Launch withdrawn")?;
                let mut result = supervise(child, None, until, &flag, OUTPUT).map(execute::combine);
                let output = match &mut result {
                    Ok(s) | Err(s) => s,
                };
                if output.len() > 60 * 1024 {
                    output.truncate(output.floor_char_boundary(60 * 1024));
                    output.push_str("\n[truncated]");
                }
                // No writer can take over the transcript while its command is running.
                drop(lease);
                done.store(true, Ordering::Release);
                notify(format!("Background {label}: {}", status(&result)));
                result
            })
            .map_err(io_error)?;
        cmd.stdin(Stdio::null());
        checkpoint(turn, until)?;
        let child = OwnedChild::spawn(&mut cmd).map_err(io_error)?;
        tx.send(child)
            .map_err(|_| "Supervisor lost after launch; inspect effects, do not repeat")?;
        jobs.push_back(Job {
            id: id.clone(),
            tool: tool.into(),
            cancel,
            ready,
            worker: Some(worker),
            result: None,
        });
        Ok(id)
    }

    pub(crate) fn control(&self, args: &str) -> Result<String> {
        let mut registry = self.lock();
        let jobs = &mut registry.jobs;
        let args = args.split_whitespace().take(3).collect::<Vec<_>>();
        let (id, stop) = match args.as_slice() {
            [] if jobs.is_empty() => return Ok("No background commands in this open session".into()),
            [] => return Ok(jobs.iter_mut().map(|j| j.show(false)).collect::<Vec<_>>().join("\n")),
            [id] => (*id, false),
            ["stop", id] => (*id, true),
            _ => return Err("Use /jobs, /jobs ID or /jobs stop ID".into()),
        };
        let job = jobs
            .iter_mut()
            .find(|j| j.id == id)
            .ok_or("Unknown background job in this open session")?;
        if stop {
            job.cancel.store(true, Ordering::Release);
            job.join();
        }
        Ok(job.show(true))
    }
}

#[cfg(test)]
mod tests;
