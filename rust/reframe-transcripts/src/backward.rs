//! Bounded backward line scanning for JSONL transcripts and their moved history files.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use memchr::memrchr;

const CHUNK_SIZE: usize = 256 * 1024;

/// Companion history file for a Claude Code transcript `<dir>/<session>.jsonl` -> `<dir>/<session>/history/history.jsonl`.
pub fn history_path(transcript: &Path) -> Option<PathBuf> {
    let stem = transcript.file_stem()?;
    let parent = transcript.parent()?;
    Some(parent.join(stem).join("history").join("history.jsonl"))
}

/// Scans lines from the end of `reader` backwards in chunks, reading at most `max_bytes`.
/// Calls `on_line` for each complete line (newest first); stops early when `on_line` returns `false`.
/// Returns the number of bytes read.
pub fn for_each_line_backward<R: Read + Seek>(
    reader: &mut R,
    max_bytes: u64,
    mut on_line: impl FnMut(&[u8]) -> bool,
) -> io::Result<u64> {
    let len = reader.seek(SeekFrom::End(0))?;
    if len == 0 || max_bytes == 0 {
        return Ok(0);
    }
    let stop_at = len.saturating_sub(max_bytes);
    let mut pos = len;
    // The parts of a line whose start is not read yet, last part first. A line with images is many chunks long: each
    // chunk is searched and copied once.
    let mut open: Vec<Vec<u8>> = Vec::new();
    let mut total_read = 0u64;

    while pos > stop_at {
        let chunk_start = pos.saturating_sub(CHUNK_SIZE as u64).max(stop_at);
        let mut buf = vec![0u8; (pos - chunk_start) as usize];
        reader.seek(SeekFrom::Start(chunk_start))?;
        reader.read_exact(&mut buf)?;
        total_read += buf.len() as u64;
        let mut end = buf.len();
        while let Some(nl) = memrchr(b'\n', &buf[..end]) {
            if !emit(&buf[nl + 1..end], &mut open, &mut on_line) {
                return Ok(total_read);
            }
            end = nl;
        }
        if chunk_start == 0 {
            emit(&buf[..end], &mut open, &mut on_line);
            break;
        }
        if end > 0 {
            buf.truncate(end);
            open.push(buf);
        }
        pos = chunk_start;
    }
    Ok(total_read)
}

/// Hands on the line that starts with `head` and goes on in the `open` parts; false when the reader wants no more.
fn emit(head: &[u8], open: &mut Vec<Vec<u8>>, on_line: &mut impl FnMut(&[u8]) -> bool) -> bool {
    if open.is_empty() {
        let line = strip_cr(head);
        return line.is_empty() || on_line(line);
    }
    let mut whole = head.to_vec();
    for part in open.drain(..).rev() {
        whole.extend_from_slice(&part);
    }
    let line = strip_cr(&whole);
    line.is_empty() || on_line(line)
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}
