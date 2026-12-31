use super::{run_git, GuardedTree, SetupReport, GIT_OUTPUT_LIMIT, GIT_QUERY_TIMEOUT};
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const RULES: &str = ".worktreeinclude";

fn entries(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|&b| b == 0).filter(|s| !s.is_empty())
}

fn ignored(root: &Path, exclude: &str, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let out = run_git(
        root,
        &["ls-files", "-z", "--others", "--ignored", exclude],
        true,
        GIT_QUERY_TIMEOUT,
        cancel,
        GIT_OUTPUT_LIMIT,
    )?;
    if !out.success() {
        return Err(out.stderr_lossy().trim().to_owned());
    }
    Ok(out.stdout)
}

pub(super) fn copy_worktree_include(
    main_root: &Path,
    src: &GuardedTree,
    dst: &GuardedTree,
    cancel: &AtomicBool,
    report: &mut SetupReport,
) {
    let matches = match match_rules(main_root, src, cancel) {
        Ok(matches) if matches.is_empty() => return,
        Ok(matches) => matches,
        Err(e) => {
            report.warnings.push(format!("Aborted .worktreeinclude copy: {e}"));
            return;
        }
    };
    let selected: HashSet<_> = entries(&matches).collect();
    let listed = match ignored(main_root, "--exclude-standard", cancel) {
        Ok(listed) => listed,
        Err(e) => {
            report
                .warnings
                .push(format!("Failed to enumerate ignored files for .worktreeinclude: {e}"));
            return;
        }
    };
    for entry in entries(&listed).filter(|entry| selected.contains(entry)) {
        if cancel.load(Ordering::Relaxed) {
            report.warnings.push("Cancelled .worktreeinclude copy".into());
            break;
        }
        let Ok(rel) = std::str::from_utf8(entry) else {
            continue;
        };
        match src.copy_to(dst, Path::new(rel)) {
            Ok(true) => report.copied_include_files.push(rel.to_owned()),
            Ok(false) => {}
            Err(e) => report
                .warnings
                .push(format!("Failed to copy \"{rel}\" from .worktreeinclude: {e}")),
        }
    }
}

fn match_rules(main_root: &Path, src: &GuardedTree, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let file = match src.open_root_file(RULES) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("could not open {RULES}: {e}")),
    };
    let mut content = String::new();
    (&file)
        .take(GIT_OUTPUT_LIMIT as u64 + 1)
        .read_to_string(&mut content)
        .map_err(|e| format!("could not read {RULES}: {e}"))?;
    if content.len() > GIT_OUTPUT_LIMIT || content.contains('\0') {
        return Err(format!("invalid or oversized {RULES}"));
    }
    let mut has_rules = false;
    for line in content.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let pattern = line.strip_prefix('!').unwrap_or(line).trim_start_matches('/');
        if pattern.is_empty() || pattern.split('/').any(|component| component == "..") {
            return Err(format!("invalid or unsafe pattern \"{line}\""));
        }
        has_rules = true;
    }
    if !has_rules {
        return Ok(Vec::new());
    }
    // With no standard excludes this is an independent selection. Git applies its own
    // anchored, basename, parent and negation behavior; intersect with standard ignores.
    // The guarded root and the read-only, deny-write/delete rules handle stay live while
    // Git opens the same root-relative file. The actual copies never use pathname opens.
    let selected = ignored(main_root, "--exclude-from=.worktreeinclude", cancel);
    drop(file);
    selected
}
