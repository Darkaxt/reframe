//! Git repository discovery, ref resolution, branch collision checks, and status inspection.

use super::identity::{file_identity, guard_no_reparse_ancestors, FileIdentity};
use crate::process::worktree::run_git;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub(super) const GIT_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const GIT_MUTATION_TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const GIT_OUTPUT_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::worktree) struct MainRepoInfo {
    pub main_root: PathBuf,
    pub main_identity: FileIdentity,
    pub common_git_dir: PathBuf,
    pub common_git_identity: FileIdentity,
    pub current_git_dir: PathBuf,
    pub is_linked_worktree: bool,
}

#[derive(Clone, Debug)]
pub(super) struct StatusInspection {
    pub branch_tip: Option<String>,
    pub current_branch: Option<String>,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub ignored_count: usize,
    pub changed_paths: Vec<String>,
    pub status_fingerprint: String,
    pub commits_ahead: Option<usize>,
    pub status_known: bool,
    pub status_error: Option<String>,
}

pub(super) fn resolve_worktree_git_dir(
    worktree_path: &Path,
    expected_common_git_dir: &FileIdentity,
    cancel: &AtomicBool,
) -> Result<FileIdentity, String> {
    let out = run_git(
        worktree_path,
        &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Err(format!(
            "Failed to resolve worktree Git admin dir: {}",
            out.stderr_lossy().trim()
        ));
    }
    let stdout = out.stdout_lossy();
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() < 2 {
        return Err("Unexpected git rev-parse output for worktree admin dir".into());
    }
    let git_id = file_identity(Path::new(lines[0]))?;
    let common_id = file_identity(Path::new(lines[1]))?;
    if !common_id.same_object(expected_common_git_dir) {
        return Err("Worktree Git admin dir does not belong to the expected repository".into());
    }
    Ok(git_id)
}

/// Resolves the canonical main Git repository root and common Git directory,
/// even when `cwd` is a subdirectory or a linked worktree (T3).
pub(in crate::worktree) fn resolve_main_repo(cwd: &Path, cancel: &AtomicBool) -> Result<MainRepoInfo, String> {
    let out = run_git(
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
            "--git-dir",
            "--is-bare-repository",
        ],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        let err = out.stderr_lossy();
        return Err(format!("Not a Git repository (or Git unavailable): {}", err.trim()));
    }
    let stdout = out.stdout_lossy();
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() < 4 {
        return Err("Unexpected git rev-parse output while resolving repository root".into());
    }
    if lines[3].eq_ignore_ascii_case("true") {
        return Err("Bare Git repositories are not supported for session worktrees".into());
    }

    let toplevel = PathBuf::from(lines[0]);
    let common_git_dir = PathBuf::from(lines[1]);
    let current_git_dir = PathBuf::from(lines[2]);

    let common_canon = common_git_dir
        .canonicalize()
        .map_err(|e| format!("Failed to canonicalize common Git dir: {e}"))?;
    let current_canon = current_git_dir
        .canonicalize()
        .map_err(|e| format!("Failed to canonicalize current Git dir: {e}"))?;
    let is_linked_worktree = common_canon != current_canon;

    let main_root_raw = if is_linked_worktree {
        primary_worktree_path(cwd, cancel)?
            .or_else(|| common_canon.parent().map(Path::to_path_buf))
            .ok_or_else(|| "Could not determine main repository root from linked worktree".to_owned())?
    } else {
        toplevel
    };

    let main_identity = file_identity(&main_root_raw)?;
    let common_git_identity = file_identity(&common_canon)?;
    guard_no_reparse_ancestors(&common_git_identity.canonical_path, &main_identity.canonical_path)?;

    Ok(MainRepoInfo {
        main_root: main_identity.canonical_path.clone(),
        main_identity,
        common_git_dir: common_git_identity.canonical_path.clone(),
        common_git_identity,
        current_git_dir: current_canon,
        is_linked_worktree,
    })
}

fn primary_worktree_path(cwd: &Path, cancel: &AtomicBool) -> Result<Option<PathBuf>, String> {
    let out = run_git(
        cwd,
        &["worktree", "list", "--porcelain"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Ok(None);
    }
    for line in out.stdout_lossy().lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Ok(Some(PathBuf::from(trimmed)));
            }
        }
    }
    Ok(None)
}

pub(super) fn has_origin_remote(main_root: &Path, cancel: &AtomicBool) -> Result<bool, String> {
    let out = run_git(
        main_root,
        &["remote"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Err(format!(
            "Failed to inspect configured Git remotes: {}",
            out.stderr_lossy().trim()
        ));
    }
    Ok(out.stdout_lossy().lines().any(|line| line.trim() == "origin"))
}

pub(super) fn detect_default_branch(main_root: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let out = run_git(
        main_root,
        &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if out.success() {
        let trimmed = out.stdout_lossy();
        let trimmed = trimmed.trim();
        if let Some(branch) = trimmed.strip_prefix("origin/") {
            if !branch.is_empty() {
                return Ok(branch.to_owned());
            }
        }
    }
    for candidate in ["main", "master"] {
        if ref_commit(main_root, &format!("refs/remotes/origin/{candidate}"), cancel)?.is_some()
            || ref_commit(main_root, &format!("refs/heads/{candidate}"), cancel)?.is_some()
        {
            return Ok(candidate.to_owned());
        }
    }
    Ok("main".to_owned())
}

pub(super) fn ref_commit(main_root: &Path, full_ref: &str, cancel: &AtomicBool) -> Result<Option<String>, String> {
    let out = run_git(
        main_root,
        &["show-ref", "--verify", "--hash", full_ref],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if out.success() {
        let sha = out.stdout_lossy().trim().to_owned();
        if !sha.is_empty() {
            return Ok(Some(sha));
        }
    }
    Ok(None)
}

pub(super) fn rev_parse_commit(cwd: &Path, rev: &str, cancel: &AtomicBool) -> Result<String, String> {
    let spec = format!("{rev}^{{commit}}");
    let out = run_git(
        cwd,
        &["rev-parse", "--verify", &spec],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Err(build_rev_parse_failure_message(rev, &out.stderr_lossy(), out.code));
    }
    let sha = out.stdout_lossy().trim().to_owned();
    if sha.is_empty() {
        return Err(build_rev_parse_failure_message(rev, "empty rev-parse output", out.code));
    }
    Ok(sha)
}

pub(super) fn build_rev_parse_failure_message(base_branch: &str, stderr: &str, exit_code: i32) -> String {
    let detail = if stderr.trim().is_empty() {
        format!("exit code {exit_code}")
    } else {
        stderr.trim().to_owned()
    };
    let hint = if base_branch == "HEAD" {
        " (HEAD has no resolvable commit — make at least one commit, or check whether git is installed and on PATH)"
    } else {
        ""
    };
    format!("Failed to resolve base branch \"{base_branch}\": {detail}{hint}")
}

pub(super) fn build_creation_failure_message(stderr: &str) -> String {
    let detail = if stderr.trim().is_empty() {
        "no error detail"
    } else {
        stderr.trim()
    };
    let long_path_hint = if detail.to_ascii_lowercase().contains("filename too long") {
        " Git rejected a long path; enable long-path support (`autoConfigureLongPaths: true`) or run `git config --local core.longpaths true` in the main repository and retry."
    } else {
        ""
    };
    format!("Failed to create worktree: {detail}{long_path_hint}")
}

pub(super) fn branch_checked_out_elsewhere(
    main_root: &Path,
    branch: &str,
    exclude_worktree: &Path,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    let out = run_git(
        main_root,
        &["worktree", "list", "--porcelain"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Err(format!(
            "Failed to list worktrees before branch deletion: {}",
            out.stderr_lossy().trim()
        ));
    }
    let exclude_canon = exclude_worktree
        .canonicalize()
        .unwrap_or_else(|_| exclude_worktree.to_path_buf());
    let target_ref = format!("refs/heads/{branch}");
    let mut current_wt: Option<PathBuf> = None;

    for line in out.stdout_lossy().lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            current_wt = Some(PathBuf::from(rest.trim()));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            if rest.trim() == target_ref {
                if let Some(wt) = &current_wt {
                    let wt_canon = wt.canonicalize().unwrap_or_else(|_| wt.clone());
                    if wt_canon != exclude_canon {
                        return Ok(true);
                    }
                }
            }
        } else if line.trim().is_empty() {
            current_wt = None;
        }
    }
    Ok(false)
}

fn unknown_status(
    branch_tip: Option<String>,
    current_branch: Option<String>,
    err: impl Into<String>,
) -> StatusInspection {
    StatusInspection {
        branch_tip,
        current_branch,
        staged_count: 0,
        unstaged_count: 0,
        untracked_count: 0,
        ignored_count: 0,
        changed_paths: Vec::new(),
        status_fingerprint: String::new(),
        commits_ahead: None,
        status_known: false,
        status_error: Some(err.into()),
    }
}

pub(super) fn inspect_worktree_status(
    worktree_path: &Path,
    original_head: Option<&str>,
    cancel: &AtomicBool,
) -> StatusInspection {
    let tip_out = run_git(
        worktree_path,
        &["rev-parse", "--verify", "HEAD"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    );
    let branch_tip = match tip_out {
        Ok(o) if o.success() => {
            let s = o.stdout_lossy().trim().to_owned();
            (!s.is_empty()).then_some(s)
        }
        Ok(o) => return unknown_status(None, None, format!("Failed to read HEAD: {}", o.stderr_lossy().trim())),
        Err(e) => return unknown_status(None, None, e),
    };

    let current_branch = run_git(
        worktree_path,
        &["branch", "--show-current"],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )
    .ok()
    .filter(|o| o.success())
    .map(|o| o.stdout_lossy().trim().to_owned())
    .filter(|s| !s.is_empty());

    let status_out = run_git(
        worktree_path,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            // Unlike matching mode, traditional + all expands explicitly ignored directories.
            "--ignored=traditional",
            "--untracked-files=all",
        ],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    );
    let (staged_count, unstaged_count, untracked_count, ignored_count, changed_paths, status_raw) = match status_out {
        Ok(o) if o.success() => {
            if std::str::from_utf8(&o.stdout).is_err() {
                return unknown_status(branch_tip, current_branch, "Git status contains a non-UTF-8 path");
            }
            let (s, u, un, ig, paths) = parse_porcelain_z(&o.stdout);
            (s, u, un, ig, paths, o.stdout)
        }
        Ok(o) => {
            return unknown_status(
                branch_tip,
                current_branch,
                format!("git status failed: {}", o.stderr_lossy().trim()),
            );
        }
        Err(e) => return unknown_status(branch_tip, current_branch, e),
    };

    let status_fingerprint = match compute_status_fingerprint(worktree_path, &status_raw, &changed_paths, cancel) {
        Ok(fp) => fp,
        Err(e) => return unknown_status(branch_tip, current_branch, e),
    };

    let (commits_ahead, status_known, status_error) = match original_head.filter(|s| !s.trim().is_empty()) {
        Some(base) => {
            let range = format!("{base}..HEAD");
            match run_git(
                worktree_path,
                &["rev-list", "--count", &range],
                true,
                GIT_QUERY_TIMEOUT,
                cancel,
                GIT_OUTPUT_LIMIT,
            ) {
                Ok(o) if o.success() => match o.stdout_lossy().trim().parse::<usize>() {
                    Ok(n) => (Some(n), true, None),
                    Err(_) => (None, false, Some("Invalid git rev-list --count output".into())),
                },
                Ok(o) => (
                    None,
                    false,
                    Some(format!(
                        "Failed to count commits ahead of {base}: {}",
                        o.stderr_lossy().trim()
                    )),
                ),
                Err(e) => (None, false, Some(e)),
            }
        }
        None => (
            None,
            false,
            Some("Missing original HEAD baseline; cannot verify unique commits".into()),
        ),
    };

    StatusInspection {
        branch_tip,
        current_branch,
        staged_count,
        unstaged_count,
        untracked_count,
        ignored_count,
        changed_paths,
        status_fingerprint,
        commits_ahead,
        status_known,
        status_error,
    }
}

const MAX_FINGERPRINT_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_FINGERPRINT_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

fn compute_status_fingerprint(
    worktree_path: &Path,
    status_raw: &[u8],
    changed_paths: &[String],
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hasher.update(b"status:");
    hasher.update(status_raw);

    for (label, args) in [
        (b"\0diff-cached:" as &[u8], &["diff", "--binary", "--cached"][..]),
        (b"\0diff-worktree:" as &[u8], &["diff", "--binary"][..]),
    ] {
        let diff_out = run_git(worktree_path, args, true, GIT_QUERY_TIMEOUT, cancel, GIT_OUTPUT_LIMIT)?;
        if !diff_out.success() {
            return Err(format!(
                "Failed to fingerprint Git diff ({:?}): {}",
                args,
                diff_out.stderr_lossy().trim()
            ));
        }
        hasher.update(label);
        hasher.update(&diff_out.stdout);
    }

    let mut total_read: u64 = 0;
    for rel in changed_paths {
        hasher.update(b"\0path:");
        hasher.update(rel.as_bytes());
        let Some(file) = open_fingerprint_file(worktree_path, rel)? else {
            hasher.update(b":deleted");
            continue;
        };
        let len = file
            .metadata()
            .map_err(|e| format!("Failed to stat opened changed path \"{rel}\": {e}"))?
            .len();
        let budget = MAX_FINGERPRINT_FILE_BYTES.min(MAX_FINGERPRINT_TOTAL_BYTES - total_read);
        if len > budget {
            return Err(format!("Changed path \"{rel}\" exceeds bounded fingerprint read limit"));
        }
        let mut bytes = Vec::new();
        file.take(len + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("Failed to read changed path \"{rel}\" for fingerprint: {e}"))?;
        if bytes.len() as u64 != len {
            return Err(format!("Changed path \"{rel}\" changed length during fingerprinting"));
        }
        total_read += len;
        hasher.update(len.to_le_bytes());
        hasher.update(b":bytes:");
        hasher.update(&bytes);
    }

    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn open_fingerprint_file(root: &Path, rel: &str) -> Result<Option<fs::File>, String> {
    const REPARSE_POINT: u32 = 0x400;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    // Git porcelain uses forward-slash relative paths. Reject Windows aliases
    // such as drive prefixes, alternate streams, and parent traversal.
    if rel.contains(['\\', ':']) || rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(format!("Cannot fingerprint unsafe or non-file Git path \"{rel}\""));
    }
    let mut full = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        full.push(part);
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Failed to stat changed path \"{rel}\": {e}")),
        };
        let expected_type = if parts.peek().is_some() {
            meta.is_dir()
        } else {
            meta.is_file()
        };
        if !expected_type || meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(format!(
                "Cannot fingerprint changed path \"{rel}\": unexpected type or reparse point"
            ));
        }
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(&full)
        .map_err(|e| format!("Failed to open changed path \"{rel}\" for fingerprint: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Failed to stat opened changed path \"{rel}\": {e}"))?;
    if !meta.is_file() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(format!(
            "Cannot fingerprint opened changed path \"{rel}\": unexpected type or reparse point"
        ));
    }
    Ok(Some(file))
}

fn parse_porcelain_z(bytes: &[u8]) -> (usize, usize, usize, usize, Vec<String>) {
    let mut staged = 0;
    let mut unstaged = 0;
    let mut untracked = 0;
    let mut ignored = 0;
    let mut paths = Vec::new();

    let mut iter = bytes.split(|&b| b == 0).peekable();
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        let path = String::from_utf8_lossy(&entry[3..]).into_owned();
        if !path.is_empty() {
            paths.push(path);
        }
        if x == b'?' && y == b'?' {
            untracked += 1;
        } else if x == b'!' && y == b'!' {
            ignored += 1;
        } else {
            if x != b' ' {
                staged += 1;
            }
            if y != b' ' {
                unstaged += 1;
            }
            // Renames/copies in -z mode have a second NUL-terminated path token.
            if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
                let _ = iter.next();
            }
        }
    }
    paths.sort();
    (staged, unstaged, untracked, ignored, paths)
}
