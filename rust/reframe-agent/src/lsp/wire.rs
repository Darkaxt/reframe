//! Stdio protocol adapted from https://github.com/Twigpine/openclaude/tree/2fb88b8/src/services/lsp/LSPClient.ts
//! One supervisor thread per generation owns the process tree. Callers hold only a link to it, so a
//! blocked request, write or creation call never decides when the tree is stopped.
use crate::job::OwnedChild;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_HEADER: usize = 8192;
const MAX_REQUESTS: usize = 8;
const QUEUE: usize = 32;
const TICK: Duration = Duration::from_millis(20);
const ROOT_CHECK: Duration = Duration::from_millis(100);
pub(super) const CANCELLED: &str = "LSP cancelled";
pub(super) const DEADLINE: &str = "LSP deadline exceeded";
type Ack = SyncSender<()>;
type Out = (Value, Option<Ack>);
type Responses = Arc<Mutex<HashMap<u64, SyncSender<Value>>>>;
type Result<T> = std::result::Result<T, String>;

fn frame(input: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    let mut budget = MAX_HEADER;
    loop {
        let mut line = Vec::new();
        let size = (&mut *input).take(budget as u64).read_until(b'\n', &mut line).ok()?;
        budget -= size;
        let line = std::str::from_utf8(&line).ok()?.strip_suffix("\r\n")?;
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case("content-length") {
            let n = value.trim().parse::<usize>().ok()?;
            if n == 0 || n > MAX_FRAME || length.replace(n).is_some() {
                return None;
            }
        }
    }
    let mut data = vec![0; length?];
    input.read_exact(&mut data).ok()?;
    let message: Value = serde_json::from_slice(&data).ok()?;
    (message["jsonrpc"] == "2.0").then_some(message)
}

fn write_frames(mut output: impl Write, queue: Receiver<Out>) -> io::Result<()> {
    for (body, ack) in queue {
        let bytes = serde_json::to_vec(&body)?;
        write!(output, "Content-Length: {}\r\n\r\n", bytes.len())?;
        output.write_all(&bytes)?;
        output.flush()?;
        #[cfg(test)]
        if body["method"] == "initialize" {
            eprintln!("LSP initialize frame written ({} bytes)", bytes.len());
        }
        if let Some(tx) = ack {
            let _ = tx.try_send(());
        }
    }
    Ok(())
}

fn dispatch(input: impl Read, queue: SyncSender<Out>, pending: Responses, publish: impl Fn(Value)) {
    let mut input = BufReader::new(input);
    while let Some(mut msg) = frame(&mut input) {
        if let Some(method) = msg["method"].as_str() {
            if let Some(id) = msg.get("id") {
                if !(id.is_string() || id.is_number()) {
                    break;
                }
                let response = if method == "workspace/configuration" {
                    let Some(items) = msg["params"]["items"].as_array().filter(|a| a.len() <= 4096) else {
                        break;
                    };
                    json!({"jsonrpc":"2.0","id":id,"result":vec![Value::Null;items.len()]})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported request"}})
                };
                if queue.try_send((response, None)).is_err() {
                    break;
                }
            } else if method == "textDocument/publishDiagnostics" {
                publish(msg["params"].take());
            }
        } else {
            let Some(id) = msg["id"].as_u64() else {
                break;
            };
            if msg.get("result").is_some() == msg.get("error").is_some() {
                break;
            }
            if let Some(tx) = pending.lock().unwrap().remove(&id) {
                let _ = tx.try_send(msg);
            }
        }
    }
}

fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}

/// A request already queued for writing.
pub(super) struct Pending {
    id: u64,
    rx: Receiver<Value>,
    deadline: Instant,
}

enum Control {
    /// The reader or writer ended on its own.
    Failed,
    Kill,
    Stop {
        uris: Vec<String>,
        deadline: Instant,
    },
}

struct Link {
    queue: Mutex<Option<SyncSender<Out>>>,
    pending: Responses,
    next: AtomicU64,
    failed: AtomicBool,
    /// Set once the supervisor finished: whether the whole tree is confirmed gone.
    closed: Mutex<Option<bool>>,
    changed: Condvar,
}

impl Link {
    fn healthy(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
    }

    fn wait<T>(&self, rx: &Receiver<T>, deadline: Instant, stop: &dyn Fn() -> bool) -> Result<T> {
        loop {
            if stop() {
                return Err(CANCELLED.into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left.min(TICK)) {
                Ok(v) => return Ok(v),
                Err(RecvTimeoutError::Disconnected) => return Err("LSP transport disconnected".into()),
                Err(RecvTimeoutError::Timeout) if !self.healthy() => {
                    return Err("LSP transport closed or malformed frame".into())
                }
                Err(RecvTimeoutError::Timeout) if left.is_zero() => return Err(DEADLINE.into()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn enqueue(&self, body: Value, ack: Option<Ack>) -> Result<()> {
        if !self.healthy() {
            return Err("LSP transport closed".into());
        }
        let queue = self.queue.lock().unwrap();
        let sent = queue.as_ref().is_some_and(|q| q.try_send((body, ack)).is_ok());
        sent.then_some(()).ok_or_else(|| "LSP write queue unavailable".into())
    }

    fn write(&self, messages: Vec<(&str, Value)>) -> Result<Receiver<()>> {
        let (tx, rx) = mpsc::sync_channel(1);
        let last = messages.len().saturating_sub(1);
        for (i, (method, params)) in messages.into_iter().enumerate() {
            self.enqueue(notification(method, params), (i == last).then(|| tx.clone()))?;
        }
        Ok(rx)
    }

    fn begin(&self, method: &str, params: Value, deadline: Instant) -> Result<Pending> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.len() >= MAX_REQUESTS {
                return Err("Too many concurrent LSP requests".into());
            }
            pending.insert(id, tx);
        }
        self.enqueue(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}), None)
            .inspect_err(|_| {
                self.pending.lock().unwrap().remove(&id);
            })?;
        Ok(Pending { id, rx, deadline })
    }

    fn finish(&self, method: &str, request: Pending, stop: &dyn Fn() -> bool) -> Result<Value> {
        let Pending { id, rx, deadline } = request;
        let result = self.wait(&rx, deadline, stop);
        self.pending.lock().unwrap().remove(&id);
        let mut reply = result?;
        if let Some(error) = reply.get("error") {
            let code = error["code"].as_i64().ok_or("Malformed LSP error")?;
            return Err(format!("LSP {method} failed ({code})"));
        }
        Ok(reply["result"].take())
    }

    /// didClose, shutdown and exit under the one retirement deadline. The caller settles the tree
    /// whatever happens here.
    fn farewell(&self, uris: Vec<String>, deadline: Instant, child: &mut OwnedChild) -> Result<()> {
        // Held requests are over; they must not use up the request limit either.
        self.pending.lock().unwrap().clear();
        for uri in uris {
            let written = self.write(vec![("textDocument/didClose", json!({"textDocument":{"uri":uri}}))])?;
            self.wait(&written, deadline, &|| false)?;
        }
        let shutdown = self.begin("shutdown", Value::Null, deadline)?;
        self.finish("shutdown", shutdown, &|| false)?;
        self.wait(&self.write(vec![("exit", Value::Null)])?, deadline, &|| false)?;
        while Instant::now() < deadline && matches!(child.0.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Run until told to stop, the transport ends or the root process exits, even while a
    /// descendant still holds the pipes. True when nobody asked for the end.
    fn supervise(&self, child: &mut OwnedChild, control: &Receiver<Control>) -> bool {
        loop {
            match control.recv_timeout(ROOT_CHECK) {
                Ok(Control::Failed) => return true,
                Ok(Control::Kill) | Err(RecvTimeoutError::Disconnected) => return false,
                Ok(Control::Stop { uris, deadline }) => {
                    let _ = self.farewell(uris, deadline, child);
                    return false;
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !matches!(child.0.try_wait(), Ok(None)) {
                        return true;
                    }
                }
            }
        }
    }

    fn close(&self, confirmed: bool) {
        *self.closed.lock().unwrap() = Some(confirmed);
        self.changed.notify_all();
    }
}

fn transport(
    link: &Arc<Link>,
    child: &mut OwnedChild,
    control: &Sender<Control>,
    queue: Receiver<Out>,
    publish: impl Fn(Value) + Send + 'static,
) -> Result<[JoinHandle<()>; 2]> {
    let input = child.0.stdout.take().ok_or("LSP output is not piped")?;
    let output = child.0.stdin.take().ok_or("LSP input is not piped")?;
    let replies = link
        .queue
        .lock()
        .unwrap()
        .clone()
        .ok_or("LSP write queue unavailable")?;
    // Signal before the flag: whoever sees the flag and drops the wire cannot get a Kill in first,
    // which would make this look like a requested end.
    let (reading, ended) = (link.clone(), control.clone());
    let reader = thread::Builder::new()
        .name("lsp-in".into())
        .spawn(move || {
            dispatch(input, replies, reading.pending.clone(), publish);
            let _ = ended.send(Control::Failed);
            reading.failed.store(true, Ordering::Release);
        })
        .map_err(|e| e.to_string())?;
    let (writing, ended) = (link.clone(), control.clone());
    let writer = thread::Builder::new()
        .name("lsp-out".into())
        .spawn(move || {
            let _ = write_frames(output, queue);
            let _ = ended.send(Control::Failed);
            writing.failed.store(true, Ordering::Release);
        })
        .map_err(|e| e.to_string())?;
    Ok([reader, writer])
}

pub(super) struct Wire {
    link: Arc<Link>,
    control: Sender<Control>,
}

impl Wire {
    /// `create` runs on the supervisor thread. When it outlives `deadline` or `stop`, the caller
    /// leaves with an error and the supervisor kills the late child as soon as it exists.
    /// `exited` runs once the tree is settled, only for an end nobody asked for.
    pub(super) fn launch(
        create: impl FnOnce() -> io::Result<OwnedChild> + Send + 'static,
        publish: impl Fn(Value) + Send + 'static,
        exited: impl FnOnce() + Send + 'static,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Self> {
        let (tx, queue) = mpsc::sync_channel(QUEUE);
        let (control, events) = mpsc::channel();
        let link = Arc::new(Link {
            queue: Mutex::new(Some(tx)),
            pending: Responses::default(),
            next: AtomicU64::new(1),
            failed: AtomicBool::new(false),
            closed: Mutex::new(None),
            changed: Condvar::new(),
        });
        let (ready, started) = mpsc::sync_channel::<Result<()>>(1);
        let (owned, signals) = (link.clone(), control.clone());
        thread::Builder::new()
            .name("lsp-own".into())
            .spawn(move || {
                if !owned.healthy() {
                    return owned.close(true);
                }
                let mut child = match create() {
                    Ok(child) => child,
                    Err(e) => {
                        owned.failed.store(true, Ordering::Release);
                        let _ = ready.try_send(Err(format!("LSP launch failed: {e}")));
                        return owned.close(true);
                    }
                };
                let mut threads = None;
                let mut unexpected = false;
                if owned.healthy() {
                    match transport(&owned, &mut child, &signals, queue, publish) {
                        Ok(handles) => {
                            threads = Some(handles);
                            let _ = ready.try_send(Ok(()));
                            unexpected = owned.supervise(&mut child, &events);
                        }
                        Err(e) => {
                            let _ = ready.try_send(Err(e));
                        }
                    }
                }
                owned.failed.store(true, Ordering::Release);
                let settled = child.settle().is_ok();
                // Dropping retries the settlement, then closes the kill-on-close job.
                drop(child);
                owned.queue.lock().unwrap().take();
                owned.close(settled);
                if unexpected {
                    exited();
                }
                if settled {
                    for handle in threads.into_iter().flatten() {
                        let _ = handle.join();
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let wire = Self { link, control };
        match wire.link.wait(&started, deadline, stop) {
            Ok(result) => result.map(|()| wire),
            Err(e) => {
                wire.kill();
                Err(if e == DEADLINE {
                    "LSP process startup timed out".into()
                } else {
                    e
                })
            }
        }
    }

    pub(super) fn healthy(&self) -> bool {
        self.link.healthy()
    }

    /// Stop the whole tree now, without waiting for it.
    pub(super) fn kill(&self) {
        self.link.failed.store(true, Ordering::Release);
        let _ = self.control.send(Control::Kill);
    }

    /// Close politely until `deadline`, then kill. Does not wait.
    pub(super) fn stop(&self, uris: Vec<String>, deadline: Instant) {
        let _ = self.control.send(Control::Stop { uris, deadline });
    }

    /// Whether the tree is confirmed gone by `deadline`.
    pub(super) fn closed(&self, deadline: Instant) -> bool {
        let guard = self.link.closed.lock().unwrap();
        let left = deadline.saturating_duration_since(Instant::now());
        let (guard, _) = self
            .link
            .changed
            .wait_timeout_while(guard, left, |closed| closed.is_none())
            .unwrap();
        *guard == Some(true)
    }

    /// Queue notifications in order, without blocking; pass the receipt to `written`.
    pub(super) fn write(&self, messages: Vec<(&str, Value)>) -> Result<Receiver<()>> {
        self.link.write(messages)
    }

    pub(super) fn written(&self, receipt: Receiver<()>, deadline: Instant, stop: &dyn Fn() -> bool) -> Result<()> {
        self.link.wait(&receipt, deadline, stop)
    }

    /// Queue a request without blocking. `finish` waits for its reply.
    pub(super) fn begin(&self, method: &str, params: Value, deadline: Instant) -> Result<Pending> {
        self.link.begin(method, params, deadline)
    }

    pub(super) fn finish(&self, method: &str, request: Pending, stop: &dyn Fn() -> bool) -> Result<Value> {
        self.link.finish(method, request, stop)
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        // After a Stop this waits its turn behind the polite close.
        let _ = self.control.send(Control::Kill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn length_is_bytes_and_ambiguous_frames_fail_closed() {
        let (tx, rx) = mpsc::sync_channel(1);
        let body = json!({"jsonrpc":"2.0","id":1,"result":"λ"});
        tx.send((body.clone(), None)).unwrap();
        drop(tx);
        let mut bytes = Vec::new();
        write_frames(&mut bytes, rx).unwrap();
        assert_eq!(frame(&mut bytes.as_slice()), Some(body));
        for invalid in [
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\n0",
            "Content-Length: 999999999\r\n\r\n",
            "Content-Length: 2\r\n\r\n{",
        ] {
            assert!(frame(&mut invalid.as_bytes()).is_none());
        }
    }
}
