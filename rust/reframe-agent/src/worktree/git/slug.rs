//! Worktree slug validation, flattening, branch naming, and destination paths.
//! Adapted from OpenClaude `src/utils/worktree.ts` (commit 2fb88b8) with
//! Windows reserved-name, trailing-dot, and Git ref-format hardening.

use std::path::{Path, PathBuf};

const MAX_WORKTREE_SLUG_LENGTH: usize = 64;

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::worktree) struct ValidatedSlug {
    pub raw: String,
    pub flat: String,
    pub branch: String,
}

fn is_windows_reserved_stem(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Validates a worktree slug against T2 requirements:
/// - Non-empty, at most 64 ASCII characters total
/// - Non-empty `/`-separated segments containing only `[a-zA-Z0-9._-]`
/// - No `.` or `..` segments, no `..` sequence, no `@{`, no `.lock` suffix
/// - No leading `-`, no trailing `.`, no Windows reserved device names
pub(in crate::worktree) fn validate_slug(slug: &str) -> Result<ValidatedSlug, String> {
    if slug.is_empty() {
        return Err("Invalid worktree name: must not be empty".into());
    }
    if slug.len() > MAX_WORKTREE_SLUG_LENGTH {
        return Err(format!(
            "Invalid worktree name: must be {MAX_WORKTREE_SLUG_LENGTH} characters or fewer (got {})",
            slug.len()
        ));
    }
    if slug.starts_with('-') {
        return Err(format!("Invalid worktree name \"{slug}\": must not start with \"-\""));
    }
    if slug.contains("..") || slug.contains("@{") {
        return Err(format!(
            "Invalid worktree name \"{slug}\": contains invalid Git ref sequence"
        ));
    }

    for segment in slug.split('/') {
        if segment.is_empty() {
            return Err(format!(
                "Invalid worktree name \"{slug}\": each \"/\"-separated segment must be non-empty"
            ));
        }
        if segment == "." || segment == ".." {
            return Err(format!(
                "Invalid worktree name \"{slug}\": must not contain \".\" or \"..\" path segments"
            ));
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(format!(
                "Invalid worktree name \"{slug}\": each \"/\"-separated segment must contain only ASCII letters, digits, dots, underscores, and dashes"
            ));
        }
        if segment.ends_with('.') {
            return Err(format!(
                "Invalid worktree name \"{slug}\": segment \"{segment}\" must not end with \".\""
            ));
        }
        if segment.to_ascii_lowercase().ends_with(".lock") {
            return Err(format!(
                "Invalid worktree name \"{slug}\": segment \"{segment}\" must not end with \".lock\""
            ));
        }
        if is_windows_reserved_stem(segment) {
            return Err(format!(
                "Invalid worktree name \"{slug}\": segment \"{segment}\" is a Windows reserved device name"
            ));
        }
    }

    let flat = slug.replace('/', "+");
    if is_windows_reserved_stem(&flat) || flat.ends_with('.') || flat.to_ascii_lowercase().ends_with(".lock") {
        return Err(format!(
            "Invalid worktree name \"{slug}\": flattened name \"{flat}\" is not valid on Windows or Git"
        ));
    }

    let branch = format!("worktree-{flat}");
    Ok(ValidatedSlug {
        raw: slug.to_owned(),
        flat,
        branch,
    })
}

pub(in crate::worktree) fn worktrees_dir(main_root: &Path) -> PathBuf {
    main_root.join(".openclaude").join("worktrees")
}

pub(in crate::worktree) fn worktree_path_for(main_root: &Path, slug: &ValidatedSlug) -> PathBuf {
    worktrees_dir(main_root).join(&slug.flat)
}
