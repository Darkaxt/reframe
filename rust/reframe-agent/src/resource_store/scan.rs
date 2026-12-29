//! One bounded pass over a stream: digest, size and whether the whole of it is UTF-8 text.
use sha2::{Digest, Sha256};
use std::{
    io::{ErrorKind, Read},
    sync::atomic::{AtomicBool, Ordering},
};

const CHUNK: usize = 64 * 1024;

pub(super) struct Scan {
    pub(super) digest: String,
    pub(super) size: u64,
    pub(super) utf8: bool,
    pub(super) nul: bool,
}

/// Validates UTF-8 across chunk borders while keeping at most one incomplete character.
struct Utf8 {
    valid: bool,
    partial: Vec<u8>,
}

impl Utf8 {
    fn update(&mut self, mut chunk: &[u8]) {
        while self.valid && !self.partial.is_empty() {
            let Some((&byte, rest)) = chunk.split_first() else {
                return;
            };
            self.partial.push(byte);
            chunk = rest;
            match std::str::from_utf8(&self.partial) {
                Ok(_) => self.partial.clear(),
                Err(e) => self.valid = e.error_len().is_none(),
            }
        }
        if !self.valid {
            return;
        }
        if let Err(e) = std::str::from_utf8(chunk) {
            self.valid = e.error_len().is_none();
            self.partial.extend_from_slice(&chunk[e.valid_up_to()..]);
        }
    }
}

pub(super) fn active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("Cancelled".into());
    }
    Ok(())
}

/// Reads the source to its end, handing each chunk to `sink`. Cancellation is checked between chunks;
/// a source that can block must observe it as well.
pub(super) fn pump(
    source: &mut impl Read,
    cancel: &AtomicBool,
    mut sink: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<Scan, String> {
    let mut buffer = vec![0; CHUNK];
    let mut digest = Sha256::new();
    let mut text = Utf8 {
        valid: true,
        partial: Vec::new(),
    };
    let (mut size, mut nul) = (0, false);
    loop {
        active(cancel)?;
        let count = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                active(cancel)?;
                return Err("Could not read the complete resource content".into());
            }
        };
        let chunk = &buffer[..count];
        digest.update(chunk);
        text.update(chunk);
        nul |= chunk.contains(&0);
        size += count as u64;
        sink(chunk)?;
    }
    active(cancel)?;
    Ok(Scan {
        digest: format!("{:x}", digest.finalize()),
        size,
        utf8: text.valid && text.partial.is_empty(),
        nul,
    })
}
