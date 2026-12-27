//! Stdio protocol adapted from https://github.com/Twigpine/openclaude/tree/2fb88b8/src/services/lsp/LSPClient.ts
use crate::job::OwnedChild;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_HEADER: usize = 8192;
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

fn write_frames(mut output: impl Write, queue: Receiver<Out>) -> std::io::Result<()> {
    for (body, ack) in queue {
        let bytes = serde_json::to_vec(&body)?;
        write!(output, "Content-Length: {}\r\n\r\n", bytes.len())?;
        output.write_all(&bytes)?;
        output.flush()?;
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

pub(super) struct Pending {
    id: u64,
    rx: Receiver<Value>,
    deadline: Instant,
}

pub(super) struct Wire {
    child: OwnedChild,
    queue: Option<SyncSender<Out>>,
    pending: Responses,
    next: AtomicU64,
    failed: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Wire {
    pub(super) fn spawn(cmd: &mut Command, publish: impl Fn(Value) + Send + 'static) -> Result<Self> {
        let mut child = OwnedChild::spawn(cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()))
            .map_err(|e| format!("LSP launch failed: {e}"))?;
        let input = child.0.stdout.take().unwrap();
        let output = child.0.stdin.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        let pending = Responses::default();
        let failed = Arc::new(AtomicBool::new(false));
        let (reader_failed, writer_failed) = (failed.clone(), failed.clone());
        let responses = pending.clone();
        let queue = tx.clone();
        let reader = thread::Builder::new()
            .name("lsp-in".into())
            .spawn(move || {
                dispatch(input, queue, responses, publish);
                reader_failed.store(true, Ordering::Release);
            })
            .map_err(|e| e.to_string())?;
        let writer = thread::Builder::new()
            .name("lsp-out".into())
            .spawn(move || {
                let _ = write_frames(output, rx);
                writer_failed.store(true, Ordering::Release);
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            queue: Some(tx),
            pending,
            next: AtomicU64::new(1),
            failed,
            threads: vec![reader, writer],
        })
    }

    pub(super) fn healthy(&self) -> bool {
        !self.failed.load(Ordering::Acquire) && self.threads.iter().all(|t| !t.is_finished())
    }

    fn wait<T>(&self, rx: Receiver<T>, cancel: &AtomicBool, deadline: Instant) -> Result<T> {
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("LSP cancelled".into());
            }
            if !self.healthy() {
                return Err("LSP transport closed or malformed frame".into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("LSP deadline exceeded".into());
            }
            match rx.recv_timeout(left.min(Duration::from_millis(20))) {
                Ok(v) => return Ok(v),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("LSP transport disconnected".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    fn send(&self, body: Value, cancel: &AtomicBool, deadline: Instant) -> Result<()> {
        if cancel.load(Ordering::Acquire) || Instant::now() >= deadline || !self.healthy() {
            return Err("LSP unavailable or cancelled".into());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.queue
            .as_ref()
            .unwrap()
            .try_send((body, Some(tx)))
            .map_err(|_| "LSP write queue unavailable")?;
        self.wait(rx, cancel, deadline)
            .inspect_err(|_| self.failed.store(true, Ordering::Release))
    }

    pub(super) fn notify(&self, method: &str, params: Value, cancel: &AtomicBool, deadline: Instant) -> Result<()> {
        self.send(
            json!({"jsonrpc":"2.0","method":method,"params":params}),
            cancel,
            deadline,
        )
    }

    pub(super) fn request(&self, method: &str, params: Value, cancel: &AtomicBool, deadline: Instant) -> Result<Value> {
        let pending = self.begin(method, params, cancel, deadline)?;
        self.finish(method, pending, cancel)
    }

    pub(super) fn begin(&self, method: &str, params: Value, cancel: &AtomicBool, deadline: Instant) -> Result<Pending> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.len() >= 8 {
                return Err("Too many concurrent LSP requests".into());
            }
            pending.insert(id, tx);
        }
        self.send(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            cancel,
            deadline,
        )
        .inspect_err(|_| {
            self.pending.lock().unwrap().remove(&id);
        })?;
        Ok(Pending { id, rx, deadline })
    }

    pub(super) fn finish(&self, method: &str, request: Pending, cancel: &AtomicBool) -> Result<Value> {
        let Pending { id, rx, deadline } = request;
        let result = self.wait(rx, cancel, deadline);
        self.pending.lock().unwrap().remove(&id);
        if result.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        let mut reply = result?;
        if let Some(error) = reply.get("error") {
            let code = error["code"].as_i64().ok_or("Malformed LSP error")?;
            return Err(format!("LSP {method} failed ({code})"));
        }
        Ok(reply["result"].take())
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        if self.healthy() {
            let until = Instant::now() + Duration::from_secs(2);
            let cancel = AtomicBool::new(false);
            let _ = self.request("shutdown", Value::Null, &cancel, until);
            let _ = self.notify("exit", Value::Null, &cancel, until);
            while Instant::now() < until && matches!(self.child.0.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.queue.take();
        if self.child.settle().is_ok() {
            for handle in self.threads.drain(..) {
                let _ = handle.join();
            }
        }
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
