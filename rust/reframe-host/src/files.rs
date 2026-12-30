//! The host's files in the profile's host folder: the token it checks (written by reframe), its descriptor
//! (`hosts/<pid>.json`, how a reframe finds it) and its log (`host.log`, one JSON object per line).

use std::fs;
use std::path::{Path, PathBuf};

use reframe_services::host_log;
pub use reframe_services::host_log::{iso, now_ms};
use serde_json::{json, Value};

use crate::protocol::{HOST_KIND, PROTOCOL_VERSION};

#[derive(Clone)]
pub struct Files {
    dir: PathBuf,
    descriptor: PathBuf,
    pid: u32,
}

impl Files {
    pub fn new(dir: &Path, pid: u32) -> Self {
        Self {
            dir: dir.to_path_buf(),
            descriptor: dir.join("hosts").join(format!("{pid}.json")),
            pid,
        }
    }

    /// The profile's quota readings (`<profile>/quota.json`; this folder is the profile's `ptyhost`).
    pub fn quota_file(&self) -> PathBuf {
        reframe_services::usage::file_in(self.dir.parent().unwrap_or(&self.dir))
    }

    /// The profile's token (made by reframe before it starts a host).
    pub fn token(&self) -> std::io::Result<String> {
        Ok(fs::read_to_string(self.dir.join("token"))?.trim().to_string())
    }

    /// Appends a line to host.log; there is nowhere to say it if that fails.
    pub fn log(&self, message: &str, details: Value) {
        host_log::append(&self.dir, self.pid, message, details);
    }

    /// Writes the descriptor whole (a temporary file renamed over it).
    pub fn write_descriptor(
        &self,
        pipe: &str,
        version: &str,
        started_at: u64,
        session_pids: &[u32],
    ) -> std::io::Result<()> {
        let descriptor = json!({
            "pid": self.pid,
            "pipe": pipe,
            "protocol": PROTOCOL_VERSION,
            "version": version,
            "startedAt": started_at,
            "sessionPids": session_pids,
            "kind": HOST_KIND,
            "observer": crate::host::OBSERVER_VERSION,
        });
        fs::create_dir_all(self.descriptor.parent().unwrap_or(&self.dir))?;
        let temp = self.descriptor.with_extension("json.tmp");
        fs::write(&temp, descriptor.to_string())?;
        fs::rename(&temp, &self.descriptor)
    }

    pub fn remove_descriptor(&self) {
        let _ = fs::remove_file(&self.descriptor);
    }
}

/// `n` random bytes as hex.
pub fn random_hex(n: usize) -> String {
    let mut bytes = vec![0u8; n];
    getrandom::fill(&mut bytes).expect("the system's random source is available");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_and_log() {
        let dir = std::env::temp_dir().join(format!("reframe-host-files-{}", random_hex(6)));
        fs::create_dir_all(&dir).unwrap();
        let files = Files::new(&dir, 77);
        files.write_descriptor(r"\\.\pipe\x", "1.2.3", 5, &[9, 10]).unwrap();
        let written: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("hosts").join("77.json")).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"pid":77,"pipe":r"\\.\pipe\x","protocol":1,"version":"1.2.3","startedAt":5,"sessionPids":[9,10],"kind":"rust","observer":1})
        );
        files.log("hello", json!({"n": 1}));
        let log: Value = serde_json::from_str(fs::read_to_string(dir.join("host.log")).unwrap().trim()).unwrap();
        assert_eq!(
            (log["message"].as_str(), log["n"].as_i64(), log["pid"].as_i64()),
            (Some("hello"), Some(1), Some(77))
        );
        files.remove_descriptor();
        assert!(!dir.join("hosts").join("77.json").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
