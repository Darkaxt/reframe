//! Bounded tail scan of agy's transcript. Never parses an entire conversation.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const MAX_TAIL: u64 = 256 * 1024;

pub(super) fn latest(path: &Path) -> Option<u64> {
    scan(std::fs::File::open(path).ok()?, MAX_TAIL).ok().flatten()
}

fn scan(mut stream: impl Read + Seek, max_tail: u64) -> io::Result<Option<u64>> {
    let end = stream.seek(SeekFrom::End(0))?;
    let from = end.saturating_sub(max_tail);
    stream.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    stream.take(end - from).read_to_end(&mut bytes)?;
    let start = if from == 0 {
        0
    } else if let Some(newline) = bytes.iter().position(|&b| b == b'\n') {
        newline + 1
    } else {
        return Ok(None);
    };
    Ok(bytes[start..].rsplit(|&b| b == b'\n').find_map(|line| {
        if !line.windows(b"CHECKPOINT".len()).any(|window| window == b"CHECKPOINT") {
            return None;
        }
        let event: serde_json::Value = serde_json::from_slice(line).ok()?;
        (event["type"] == "CHECKPOINT" && event["source"] == "SYSTEM" && event["status"] == "DONE")
            .then(|| event["step_index"].as_u64())
            .flatten()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_partial_lines_and_unfinished_or_non_system_checkpoints() {
        let mut log = vec![b'x'; 2000];
        log.extend_from_slice(
            br#"
{"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","step_index":12}
{"type":"CHECKPOINT","source":"USER","status":"DONE","step_index":13}
{"type":"CHECKPOINT","source":"SYSTEM","status":"RUNNING","step_index":14}
{"type":"CHECKPOINT","source":"SYSTEM","status":"DONE","step_index":15"#,
        );
        assert_eq!(scan(io::Cursor::new(&log), 512).unwrap(), Some(12));
        assert_eq!(scan(io::Cursor::new(&log), 40).unwrap(), None);
    }
}
