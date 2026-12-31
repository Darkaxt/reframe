//! Console `/ide open` command (#402 T17).
//! Discovers editors exclusively from trusted Windows installation roots
//! (never arbitrary PATH entries), rejects symlinks/redirected paths, rechecks
//! both the executable and `Session::checked_editor_root()` immediately before
//! launch, and supports Escape cancellation and manual fallback.

use super::input::{read_modal_line, ModalInput};
use reframe_agent::Session;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorChoice {
    pub name: &'static str,
    pub executable: PathBuf,
    pub trusted_root: PathBuf,
}

struct Candidate {
    name: &'static str,
    exe: &'static str,
    relative_dirs: &'static [&'static str],
}

const CANDIDATES: &[Candidate] = &[
    Candidate {
        name: "Visual Studio Code",
        exe: "Code.exe",
        relative_dirs: &[r"Programs\Microsoft VS Code", "Microsoft VS Code"],
    },
    Candidate {
        name: "Visual Studio Code Insiders",
        exe: "Code - Insiders.exe",
        relative_dirs: &[r"Programs\Microsoft VS Code Insiders", "Microsoft VS Code Insiders"],
    },
    Candidate {
        name: "Cursor",
        exe: "Cursor.exe",
        relative_dirs: &[r"Programs\cursor", "cursor"],
    },
    Candidate {
        name: "Windsurf",
        exe: "Windsurf.exe",
        relative_dirs: &[r"Programs\Windsurf", "Windsurf"],
    },
    Candidate {
        name: "Zed",
        exe: "Zed.exe",
        relative_dirs: &[r"Programs\Zed", "Zed"],
    },
    Candidate {
        name: "Sublime Text",
        exe: "subl.exe",
        relative_dirs: &["Sublime Text", "Sublime Text 3"],
    },
    Candidate {
        name: "Notepad++",
        exe: "notepad++.exe",
        relative_dirs: &["Notepad++"],
    },
    Candidate {
        name: "RustRover",
        exe: "rustrover64.exe",
        relative_dirs: &[r"Programs\RustRover\bin"],
    },
    Candidate {
        name: "IntelliJ IDEA",
        exe: "idea64.exe",
        relative_dirs: &[
            r"Programs\IntelliJ IDEA Ultimate\bin",
            r"Programs\IntelliJ IDEA Community Edition\bin",
        ],
    },
    Candidate {
        name: "CLion",
        exe: "clion64.exe",
        relative_dirs: &[r"Programs\CLion\bin"],
    },
    Candidate {
        name: "Rider",
        exe: "rider64.exe",
        relative_dirs: &[r"Programs\Rider\bin"],
    },
    Candidate {
        name: "Visual Studio",
        exe: "devenv.exe",
        relative_dirs: &[
            r"Microsoft Visual Studio\2022\Community\Common7\IDE",
            r"Microsoft Visual Studio\2022\Professional\Common7\IDE",
            r"Microsoft Visual Studio\2022\Enterprise\Common7\IDE",
        ],
    },
];

/// Validate that `path` is an existing regular non-symlink `.exe` whose canonical
/// target remains inside the canonicalized `trusted_root` (no junction/symlink redirection).
pub fn validate_trusted_executable(path: &Path, trusted_root: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || !trusted_root.is_absolute() {
        return None;
    }
    let ext = path.extension().and_then(|e| e.to_str())?;
    if !ext.eq_ignore_ascii_case("exe") {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let root_meta = fs::symlink_metadata(trusted_root).ok()?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return None;
    }
    let canonical_exe = fs::canonicalize(path).ok()?;
    let canonical_root = fs::canonicalize(trusted_root).ok()?;
    if !canonical_exe.starts_with(&canonical_root) {
        return None;
    }
    Some(canonical_exe)
}

/// Discover editors exclusively under trusted Windows installation roots (never PATH).
pub fn discover_editors() -> Vec<EditorChoice> {
    let mut bases = Vec::new();
    for var in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(val) = env::var_os(var) {
            let p = PathBuf::from(val);
            if p.is_absolute() && fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
                bases.push(p);
            }
        }
    }

    let mut found = Vec::new();
    for cand in CANDIDATES {
        for base in &bases {
            let mut matched = None;
            for rel in cand.relative_dirs {
                let probe = base.join(rel).join(cand.exe);
                if let Some(valid) = validate_trusted_executable(&probe, base) {
                    matched = Some((valid, base.clone()));
                    break;
                }
            }
            if let Some((executable, trusted_root)) = matched {
                found.push(EditorChoice {
                    name: cand.name,
                    executable,
                    trusted_root,
                });
                break;
            }
        }
    }
    found
}

/// Parse user choice from the editor picker. `None` means cancelled.
pub fn parse_selection(input: &str, count: usize) -> Result<Option<usize>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("cancel")
        || trimmed.eq_ignore_ascii_case("c")
        || trimmed.contains('\x1b')
    {
        return Ok(None);
    }
    let num: usize = trimmed
        .parse()
        .map_err(|_| format!("Enter a number from 1 to {count}, or leave blank to cancel."))?;
    num.checked_sub(1)
        .filter(|&i| i < count)
        .map(Some)
        .ok_or_else(|| format!("Choice out of range (1..={count})."))
}

/// Handle `/ide open` interactively in the foreground console.
pub fn handle_ide_command(args: &str, session: &Session, interactive: bool) -> Result<String, String> {
    if args.trim() != "open" {
        return Err("Usage: /ide open".into());
    }
    if !interactive {
        return Err("/ide open requires an interactive foreground terminal.".into());
    }
    let target = session.checked_editor_root()?;
    let editors = discover_editors();
    if editors.is_empty() {
        return Ok(format!(
            "No trusted installed editor found. Open manually: {}",
            target.display()
        ));
    }
    eprintln!("\nOpen active checkout in editor:\n  Target: {}", target.display());
    for (idx, ed) in editors.iter().enumerate() {
        eprintln!("  {}. {} ({})", idx + 1, ed.name, ed.executable.display());
    }
    eprint!("Select editor [1-{}], Esc or Enter to cancel: ", editors.len());
    let _ = io::stderr().flush();

    let line = match read_modal_line(interactive) {
        Ok(ModalInput::Line(l)) => l,
        Ok(ModalInput::Escape | ModalInput::Eof) => return Ok("Editor launch cancelled.".into()),
        Err(_) => return Err(format!("Input interrupted. Open manually: {}", target.display())),
    };
    let Some(idx) = parse_selection(&line, editors.len())? else {
        return Ok("Editor launch cancelled.".into());
    };
    let chosen = &editors[idx];
    // Revalidate checkout root after picker selection; never launch if changed.
    let revalidated = session.checked_editor_root()?;
    if revalidated != target {
        return Err(format!(
            "Active checkout root changed while selecting editor (was {}, now {}); launch cancelled.",
            target.display(),
            revalidated.display()
        ));
    }
    let exe = validate_trusted_executable(&chosen.executable, &chosen.trusted_root).ok_or_else(|| {
        format!(
            "Editor binary is no longer valid under its trusted install root. Open manually: {}",
            revalidated.display()
        )
    })?;

    match Command::new(&exe).arg(&revalidated).spawn() {
        Ok(_) => Ok(format!("Opened {} in {}.", revalidated.display(), chosen.name)),
        Err(e) => Ok(format!(
            "Could not launch {}: {e}. Open manually: {}",
            chosen.name,
            revalidated.display()
        )),
    }
}
