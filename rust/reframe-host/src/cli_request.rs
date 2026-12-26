//! Bounded CLI calls, with explicit distinction between transport and API failure.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub(crate) enum Error {
    Offline,
    Refused(String),
}

pub(crate) fn run(program: &str, args: &[&str], cwd: Option<&Path>, timeout: Duration) -> Result<Vec<u8>, Error> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| Error::Refused(format!("{program} unavailable: {e}")))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = stdout.join().unwrap_or_default();
                let error = stderr.join().unwrap_or_default();
                if status.success() {
                    return Ok(output);
                }
                let error = String::from_utf8_lossy(&error);
                return Err(classify(&error));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                let _ = child.wait();
                return match result {
                    Err(_) => Err(Error::Refused(format!("Could not wait for {program}"))),
                    _ => Err(Error::Offline),
                };
            }
        }
    }
}

fn classify(text: &str) -> Error {
    let lower = text.to_ascii_lowercase();
    if [
        "error connecting to",
        "no such host",
        "connection refused",
        "connection reset",
        "network is unreachable",
        "i/o timeout",
        "tls handshake timeout",
        "context deadline exceeded",
    ]
    .iter()
    .any(|message| lower.contains(message))
        && !lower.contains("http ")
    {
        return Error::Offline;
    }
    Error::Refused(text.trim().lines().last().unwrap_or("CLI request failed").to_owned())
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        const LIMIT: u64 = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = (&mut pipe).take(LIMIT).read_to_end(&mut bytes);
            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        }
        bytes
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inaccessible_issue_is_not_treated_as_offline() {
        assert!(matches!(classify("gh: Not Found (HTTP 404)"), Error::Refused(_)));
        assert!(matches!(classify("error connecting to api.github.com"), Error::Offline));
    }
}
