//! Per-user activation, option and recommendation state. One atomic encrypted overlay
//! over the OpenClaude 2fb88b8 installed_plugins.json + known_marketplaces.json catalog.
use crate::{files, vault};
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;
const LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn optional(root: &Path, relative: &str) -> Result<Option<Value>> {
    use std::path::Component;
    let mut path = root.to_owned();
    for component in Path::new(relative).components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(name) if files::normal_component(name) => path.push(name),
            _ => return Err("Invalid plugin metadata path".into()),
        }
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("Cannot inspect plugin metadata".into()),
            Ok(_) => {
                files::existing(root, &path)?;
            }
        }
    }
    let raw = files::bytes(&path, LIMIT)?;
    let metadata: Value = serde_json::from_slice(raw.strip_prefix(&[239, 187, 191]).unwrap_or(&raw))
        .map_err(|_| "Invalid plugin JSON")?;
    if !metadata.is_object() {
        return Err("Expected a plugin metadata object".into());
    }
    Ok(Some(metadata))
}

pub(super) fn local(path: &Path) -> Result<PathBuf> {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    if !matches!(parts.next(),Some(Component::Prefix(prefix)) if matches!(prefix.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
        || !matches!(parts.next(), Some(Component::RootDir))
    {
        return Err("Expected a local plugin directory".into());
    }
    let mut base = path.to_owned();
    for _ in parts.clone() {
        base.pop();
    }
    files::existing(&base, parts.as_path())
}

pub(super) fn load(home: &Path) -> Result<Value> {
    let path = home.join("plugins/reframe.dpapi");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(
                json!({"version":1,"revision":0,"installed":{},"removed":{},"options":{},"markets":{},"preferences":{}}),
            )
        }
        Err(_) => return Err("Cannot inspect plugin settings".into()),
        _ => {}
    }
    let mut bytes = files::bytes(&local(&path)?, LIMIT)?;
    let mut plain = vault::crypt(&mut bytes, false)?;
    let result = serde_json::from_slice::<Value>(&plain);
    plain.fill(0);
    let value = result.map_err(|_| "Invalid protected plugin settings")?;
    if value["version"] != 1
        || value["revision"].as_u64().is_none()
        || ["installed", "removed", "options", "markets", "preferences"]
            .iter()
            .any(|key| !value[*key].is_object())
    {
        return Err("Invalid protected plugin settings format".into());
    }
    Ok(value)
}

pub(super) fn update(home: &Path, expected: &Value, change: impl FnOnce(&mut Value)) -> Result<()> {
    let dir = home.join("plugins");
    fs::create_dir_all(&dir).map_err(|_| "Cannot create plugin settings directory")?;
    let dir = local(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("reframe.lock"))
        .map_err(|_| "Cannot open plugin settings lock")?;
    lock.try_lock_exclusive()
        .map_err(|_| "Plugin settings busy; no change made")?;
    let mut data = load(home)?;
    if &data != expected {
        return Err("Plugin settings changed; reload and review again".into());
    }
    change(&mut data);
    data["revision"] = json!(expected["revision"]
        .as_u64()
        .and_then(|n| n.checked_add(1))
        .ok_or("Invalid plugin revision")?);
    let mut bytes = serde_json::to_vec(&data).map_err(|_| "Invalid plugin settings")?;
    let encrypted = vault::crypt(&mut bytes, true);
    bytes.fill(0);
    let encrypted = encrypted?;
    if encrypted.len() > LIMIT {
        return Err("Plugin settings exceed storage bound".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|_| "Cannot prepare plugin settings")?;
    tmp.write_all(&encrypted)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "Cannot write plugin settings")?;
    tmp.persist(dir.join("reframe.dpapi"))
        .map_err(|_| "Cannot publish plugin settings")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn competing_catalog_change_cannot_reapply_earlier_consent() {
        let dir = tempfile::tempdir().unwrap();
        let before = load(dir.path()).unwrap();
        update(dir.path(), &before, |s| {
            s["options"]["fixture@inline"] = json!({"value":"synthetic-value"})
        })
        .unwrap();
        assert!(update(dir.path(), &before, |s| s["options"] = json!({})).is_err());
        assert_eq!(
            load(dir.path()).unwrap()["options"]["fixture@inline"]["value"],
            "synthetic-value"
        );
        assert!(!fs::read(dir.path().join("plugins/reframe.dpapi"))
            .unwrap()
            .windows(15)
            .any(|s| s == b"synthetic-value"));
    }
}
