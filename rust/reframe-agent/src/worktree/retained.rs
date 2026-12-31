//! Private receipts that let a new chat find a kept worktree by its exact name,
//! after OpenClaude's reuse by name (src/utils/worktree.ts @ 2fb88b8). They live
//! in the user's profile, never in the repository. A receipt says where a
//! checkout was and what it was. It carries no right to change or remove it.
use super::{
    git::FileIdentity,
    state::{checkout_key, presence, Presence},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const VERSION: u64 = 1;
const MAX_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 4096;
/// Enough to verify the checkout again. No conversation, transcript or role.
const FIELDS: [&str; 15] = [
    "slug",
    "backend",
    "worktree_path",
    "worktree_identity",
    "effective_root",
    "main_root",
    "main_identity",
    "common_git_dir",
    "common_git_identity",
    "git_dir",
    "git_identity",
    "original_head_commit",
    "base_ref",
    "hook_created_during_run",
    "scoped_git",
];

#[cfg(test)]
thread_local! {
    pub(super) static TEST_STORE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(not(test))]
fn store() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("Missing LOCALAPPDATA")?;
    Ok(PathBuf::from(base).join("ReframeAgent").join("worktrees"))
}
#[cfg(test)]
fn store() -> Result<PathBuf, String> {
    TEST_STORE
        .with(|s| s.borrow().clone())
        .ok_or_else(|| "No synthetic receipt store".into())
}

pub(super) fn lease_folder() -> Result<PathBuf, String> {
    Ok(store()?.join("leases"))
}

fn folder(repository: &FileIdentity) -> Result<PathBuf, String> {
    Ok(store()?.join(checkout_key(repository)))
}
fn prefix(name: &str) -> String {
    Sha256::digest(name.as_bytes())
        .iter()
        .take(12)
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn file_name(record: &Value) -> Result<String, String> {
    let checkout = FileIdentity::from_value(&record["worktree_identity"])?;
    let name = record["slug"].as_str().ok_or("Missing worktree name")?;
    Ok(format!("{}-{}.json", prefix(name), checkout_key(&checkout)))
}
fn repository(record: &Value) -> Result<FileIdentity, String> {
    FileIdentity::from_value(&record["main_identity"])
}

/// `branch` is what the checkout is on now, which can differ from its first one.
pub(super) fn save(record: &Value, branch: Option<&str>) -> Result<(), String> {
    let folder = folder(&repository(record)?)?;
    let mut receipt = json!({"version":VERSION,"generation":Uuid::new_v4().to_string(),"branch":branch});
    for key in FIELDS {
        if let Some(value) = record.get(key) {
            receipt[key] = value.clone();
        }
    }
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(&folder)?;
        let mut file = tempfile::NamedTempFile::new_in(&folder)?;
        file.write_all(receipt.to_string().as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(folder.join(file_name(record).map_err(std::io::Error::other)?))
            .map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e| format!("its receipt could not be saved: {e}"))
}

fn read(path: &Path) -> Result<Value, String> {
    let mut data = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES + 1).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_BYTES {
        return Err("too large".into());
    }
    let receipt: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
    if receipt["version"] != VERSION || !receipt["generation"].is_string() {
        return Err("unsupported version".into());
    }
    Ok(receipt)
}

/// The one kept checkout with this exact name in this repository. Gone ones
/// don't count. A replaced, unreadable or second one stops the reuse.
pub(super) fn find(main: &FileIdentity, name: &str) -> Result<Option<Value>, String> {
    let entries = match fs::read_dir(folder(main)?) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read kept worktrees: {e}")),
    };
    let prefix = format!("{}-", prefix(name));
    let mut found: Option<Value> = None;
    for (count, entry) in entries.enumerate() {
        if count >= MAX_FILES {
            return Err("Too many kept worktrees recorded for this repository".into());
        }
        let entry = entry.map_err(|e| format!("Cannot read kept worktrees: {e}"))?;
        let file = entry.file_name();
        if !file
            .to_str()
            .is_some_and(|f| f.starts_with(&prefix) && f.ends_with(".json"))
        {
            continue;
        }
        let receipt = read(&entry.path())
            .map_err(|e| format!("Cannot use the kept worktree receipt {}: {e}", entry.path().display()))?;
        if receipt["slug"] != name || !repository(&receipt).is_ok_and(|id| id.same_object(main)) {
            return Err(format!(
                "Kept worktree receipt {} does not match its name or repository",
                entry.path().display()
            ));
        }
        match presence(&receipt) {
            Presence::Missing => {}
            Presence::Same if found.is_none() => found = Some(receipt),
            Presence::Same => {
                return Err(format!(
                    "More than one kept worktree is named \"{name}\"; choose another name"
                ))
            }
            Presence::Replaced | Presence::Unknown => {
                return Err(format!(
                    "The kept worktree \"{name}\" at {} was replaced or cannot be verified. It was left untouched; choose another name",
                    receipt["effective_root"].as_str().unwrap_or("its recorded path")
                ))
            }
        }
    }
    Ok(found)
}

/// After a verified removal. A leftover receipt is harmless: its checkout is gone.
pub(super) fn forget(record: &Value) {
    if let (Ok(folder), Ok(name)) = (repository(record).and_then(|r| folder(&r)), file_name(record)) {
        let _ = fs::remove_file(folder.join(name));
    }
}
