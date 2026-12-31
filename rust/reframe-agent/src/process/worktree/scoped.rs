//! Durable, non-secret scoped Git configuration for linked worktrees (T20).
//! Applies checkout-scoped options to individual `std::process::Command` instances
//! via Git's `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_<i>` / `GIT_CONFIG_VALUE_<i>`
//! environment variables (never process-global, never mutating shared `.git/config`).

use serde_json::{json, Value};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const SCOPED_GIT_VERSION: u64 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScopedGitConfig {
    pub long_paths: bool,
    pub hooks_path: Option<String>,
    pub custom_hooks_path_preserved: bool,
    pub persisted_in_worktree_config: bool,
    pub manual_invocation: Option<String>,
}

fn validate_config_value(val: &str, label: &str) -> Result<(), String> {
    if val.is_empty() || val.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
        return Err(format!("Invalid scoped Git {label} value"));
    }
    Ok(())
}

fn ps_single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

impl ScopedGitConfig {
    /// Builds a PowerShell-safe manual `git -c ... <git-subcommand>` hint for
    /// external use when options are not persisted in worktree-local Git config.
    /// Uses single-quoted PowerShell literals (escaping `'` as `''`) so `$` and
    /// backticks in paths are never interpolated.
    pub(crate) fn format_manual_invocation(&self) -> Option<String> {
        if self.persisted_in_worktree_config {
            return None;
        }
        let mut parts = Vec::new();
        if self.long_paths {
            parts.push("-c core.longpaths=true".to_owned());
        }
        if let Some(hooks) = &self.hooks_path {
            let arg = ps_single_quote(&format!("core.hooksPath={hooks}"));
            parts.push(format!("-c {arg}"));
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("git {} <git-subcommand>", parts.join(" ")))
        }
    }

    /// Returns Git `GIT_CONFIG_*` environment pairs for managed child commands
    /// when options are not persisted in worktree-local Git config.
    pub(crate) fn env_pairs(&self) -> Result<Vec<(String, String)>, String> {
        if self.persisted_in_worktree_config {
            return Ok(Vec::new());
        }
        let mut entries: Vec<(&str, String)> = Vec::new();
        if self.long_paths {
            entries.push(("core.longpaths", "true".to_owned()));
        }
        if let Some(hooks) = &self.hooks_path {
            validate_config_value(hooks, "core.hooksPath")?;
            entries.push(("core.hooksPath", hooks.clone()));
        }
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(1 + entries.len() * 2);
        out.push(("GIT_CONFIG_COUNT".to_owned(), entries.len().to_string()));
        for (idx, (k, v)) in entries.into_iter().enumerate() {
            out.push((format!("GIT_CONFIG_KEY_{idx}"), k.to_owned()));
            out.push((format!("GIT_CONFIG_VALUE_{idx}"), v));
        }
        Ok(out)
    }

    /// Applies scoped Git options directly to `cmd` (never process-global).
    /// Returns `Ok(true)` if any scoped env variables were added.
    pub(crate) fn apply_to_command(&self, cmd: &mut Command) -> Result<bool, String> {
        let pairs = self.env_pairs()?;
        if pairs.is_empty() {
            return Ok(false);
        }
        for (k, v) in pairs {
            cmd.env(k, v);
        }
        Ok(true)
    }

    pub(crate) fn to_value(&self) -> Value {
        json!({
            "version": SCOPED_GIT_VERSION,
            "long_paths": self.long_paths,
            "hooks_path": self.hooks_path,
            "custom_hooks_path_preserved": self.custom_hooks_path_preserved,
            "persisted_in_worktree_config": self.persisted_in_worktree_config,
            "manual_invocation": self.manual_invocation,
        })
    }

    pub(crate) fn from_value(v: &Value) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| "expected scoped_git JSON object".to_owned())?;
        let version = obj.get("version").and_then(Value::as_u64).unwrap_or(SCOPED_GIT_VERSION);
        if version != SCOPED_GIT_VERSION {
            return Err(format!("Unsupported scoped_git version: {version}"));
        }
        let long_paths = obj.get("long_paths").and_then(Value::as_bool).unwrap_or(false);
        let hooks_path = match obj.get("hooks_path") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                validate_config_value(s, "core.hooksPath")?;
                Some(s.clone())
            }
            _ => return Err("Invalid hooks_path in scoped_git".into()),
        };
        let custom_hooks_path_preserved = obj
            .get("custom_hooks_path_preserved")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let persisted_in_worktree_config = obj
            .get("persisted_in_worktree_config")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let manual_invocation = match obj.get("manual_invocation") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            _ => return Err("Invalid manual_invocation in scoped_git".into()),
        };
        let mut cfg = Self {
            long_paths,
            hooks_path,
            custom_hooks_path_preserved,
            persisted_in_worktree_config,
            manual_invocation,
        };
        if cfg.manual_invocation.is_none() {
            cfg.manual_invocation = cfg.format_manual_invocation();
        }
        Ok(cfg)
    }
}

/// Applies `scoped` Git options to a managed `Command` for a verified checkout.
/// Verifies `verified_checkout` is an existing directory and any `hooks_path` is
/// an existing non-reparse directory before injecting `GIT_CONFIG_*` variables.
pub(crate) fn apply_scoped_git_config(
    cmd: &mut Command,
    verified_checkout: &Path,
    scoped: &ScopedGitConfig,
) -> Result<bool, String> {
    if !verified_checkout.is_dir() {
        return Err(format!(
            "Verified checkout directory unavailable: {}",
            verified_checkout.display()
        ));
    }
    if !scoped.persisted_in_worktree_config {
        if let Some(hooks) = &scoped.hooks_path {
            let hooks_path = Path::new(hooks);
            let meta = fs::symlink_metadata(hooks_path)
                .map_err(|e| format!("Scoped core.hooksPath unavailable ({hooks}): {e}"))?;
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_dir() {
                return Err(format!(
                    "Refusing scoped core.hooksPath ({hooks}): not a non-reparse directory"
                ));
            }
        }
    }
    scoped.apply_to_command(cmd)
}
