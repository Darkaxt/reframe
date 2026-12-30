//! A new task's folder, of its own also when several threads make a task of the same name at the same time.

use std::io::{ErrorKind, Result};
use std::path::Path;

use super::{save, Field, Fields};

/// The folder name for a task called `name`, before a number is added to it.
fn slug_of(name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 60 {
            break;
        }
    }
    match slug.trim_end_matches('-') {
        "" => "task".to_owned(),
        slug => slug.to_owned(),
    }
}

/// Saves a new task under the first id that is free: whoever makes the folder has it.
pub(super) fn save_new(dir: &Path, name: &str, mut fields: Fields) -> Result<String> {
    std::fs::create_dir_all(dir)?;
    let slug = slug_of(name);
    let mut n = 1;
    let id = loop {
        let id = if n == 1 { slug.clone() } else { format!("{slug}-{n}") };
        match std::fs::create_dir(dir.join(&id)) {
            Ok(()) => break id,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    fields.insert("id".into(), Field::Text(id.clone()));
    let folder = dir.join(&id);
    if let Err(e) = save(&folder, &fields) {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e);
    }
    Ok(id)
}
