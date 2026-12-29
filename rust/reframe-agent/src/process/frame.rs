//! Inbound MCP stdio framing on private spools. A line has the limit of OpenClaude 2fb88b8
//! src/services/mcp/stdioTransport.ts, but a line above `MEMORY` goes to a private
//! temporary file, which Windows deletes when the last user of the line is dropped, also after a crash.
use super::rpc::RpcError;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::{fmt, io, mem, thread};

pub(crate) mod json;
pub(crate) mod reply;

/// One message with its line end. The original (stdioTransport.ts:45-55) compares the limit with everything it has
/// buffered, including the start of the next message if that came in the same chunk. A message of exactly the limit
/// then passes or fails by how the pipe happened to split the stream, so here only the message itself counts.
const WIRE_LIMIT: u64 = 128 * 1024 * 1024;
const CHUNK: usize = 64 * 1024;
/// Larger spools go to disk. Also the most a writer holds before it writes, plus one chunk.
const MEMORY: usize = 128 * 1024;
/// Complete messages waiting for the caller. After that the server blocks on its own pipe.
const QUEUE: usize = 4;

pub(super) type Frame = std::result::Result<Spool, RpcError>;

enum Store {
    Memory(Vec<u8>),
    /// Opened without sharing and with delete-on-close, so no other process can read or replace it.
    File(File),
}

/// Complete, immutable bytes. Clones and all ranges share one buffer or one file handle.
#[derive(Clone)]
pub(crate) struct Spool {
    store: Arc<Store>,
    len: u64,
    units: u64,
}

/// Never prints content: it may be private and large.
impl fmt::Debug for Spool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Spool({} bytes)", self.len)
    }
}

impl Spool {
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Length as a JavaScript string. Only meaningful for UTF-8 text.
    pub(crate) fn utf16_units(&self) -> u64 {
        self.units
    }

    pub(crate) fn reader(&self) -> SpoolReader {
        SpoolReader {
            spool: self.clone(),
            at: 0,
        }
    }

    fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
        match &*self.store {
            Store::Memory(bytes) => {
                let start = usize::try_from(offset).map_or(bytes.len(), |start| start.min(bytes.len()));
                let count = buffer.len().min(bytes.len() - start);
                buffer[..count].copy_from_slice(&bytes[start..start + count]);
                Ok(count)
            }
            // The offset is explicit, so readers of one handle do not disturb each other.
            Store::File(file) => loop {
                match file.seek_read(buffer, offset) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    result => return result,
                }
            },
        }
    }
}

pub(crate) struct SpoolReader {
    spool: Spool,
    at: u64,
}

impl Read for SpoolReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.spool.read_at(buffer, self.at)?;
        self.at += count as u64;
        Ok(count)
    }
}

/// Collects output of any size. Dropping it unfinished removes everything written.
pub(crate) struct SpoolWriter {
    dir: PathBuf,
    tail: Vec<u8>,
    file: Option<File>,
    written: u64,
    units: u64,
}

impl SpoolWriter {
    pub(crate) fn new() -> Self {
        Self::within(std::env::temp_dir())
    }

    fn within(dir: PathBuf) -> Self {
        Self {
            dir,
            tail: Vec::new(),
            file: None,
            written: 0,
            units: 0,
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.written + self.tail.len() as u64
    }

    fn spill(&mut self) -> io::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            None => self.file.insert(tempfile::tempfile_in(&self.dir)?),
        };
        file.write_all(&self.tail)?;
        self.written += self.tail.len() as u64;
        self.tail.clear();
        Ok(())
    }

    pub(crate) fn finish(mut self) -> io::Result<Spool> {
        if self.file.is_some() {
            self.spill()?;
        }
        let len = self.len();
        Ok(Spool {
            store: Arc::new(match self.file {
                Some(file) => Store::File(file),
                None => Store::Memory(self.tail),
            }),
            len,
            units: self.units,
        })
    }
}

impl Write for SpoolWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let bytes = &bytes[..bytes.len().min(CHUNK)];
        self.tail.extend_from_slice(bytes);
        // One unit per character, two for those of four bytes.
        self.units += bytes.iter().filter(|b| **b & 0xC0 != 0x80).count() as u64;
        self.units += bytes.iter().filter(|b| **b >= 0xF0).count() as u64;
        if self.tail.len() > MEMORY {
            self.spill()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn storage_error(error: impl fmt::Display) -> RpcError {
    RpcError::Storage(format!("MCP temporary storage failed: {error}"))
}

/// Splits the stream into lines. The content is checked by the receiver, which knows the deadline.
pub(super) fn read_frames(stdout: impl Read + Send + 'static) -> Receiver<Frame> {
    frames_within(stdout, WIRE_LIMIT, &std::env::temp_dir())
}

fn frames_within(mut stdout: impl Read + Send + 'static, limit: u64, dir: &Path) -> Receiver<Frame> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let mut line = SpoolWriter::within(dir.to_owned());
    thread::spawn(move || {
        let mut chunk = vec![0; CHUNK];
        loop {
            let count = match stdout.read(&mut chunk) {
                Ok(0) if line.len() == 0 => return,
                Ok(0) => {
                    let _ = tx.send(Err(RpcError::MalformedFrame("unterminated MCP frame".into())));
                    return;
                }
                Ok(count) => count,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.send(Err(RpcError::Disconnected(e.to_string())));
                    return;
                }
            };
            // The position in the stream is lost after an error, so it is always the last item.
            if let Err(error) = split(&chunk[..count], limit, &mut line, |frame| tx.send(Ok(frame)).is_ok()) {
                if let Some(error) = error {
                    let _ = tx.send(Err(error));
                }
                return;
            }
        }
    });
    rx
}

/// `Err(None)` means that nobody receives any more.
fn split(
    mut rest: &[u8],
    limit: u64,
    line: &mut SpoolWriter,
    mut publish: impl FnMut(Spool) -> bool,
) -> std::result::Result<(), Option<RpcError>> {
    while !rest.is_empty() {
        let end = rest.iter().position(|b| *b == b'\n');
        let (part, next) = rest.split_at(end.map_or(rest.len(), |end| end + 1));
        if line.len() + part.len() as u64 > limit {
            return Err(Some(RpcError::MalformedFrame(format!(
                "MCP frame exceeded {limit} bytes"
            ))));
        }
        line.write_all(part).map_err(|e| Some(storage_error(e)))?;
        rest = next;
        if end.is_some() {
            let empty = SpoolWriter::within(line.dir.clone());
            let frame = mem::replace(line, empty).finish();
            if !publish(frame.map_err(|e| Some(storage_error(e)))?) {
                return Err(None);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
