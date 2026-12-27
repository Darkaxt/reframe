//! Acquisition for approved catalogs only. See OpenClaude 2fb88b8 pluginLoader.ts and officialMarketplaceGcs.ts.
use super::{store, token, Result};
use crate::{files, process, web};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
const MAX: usize = 64 * 1024 * 1024;
const MIRROR: &str = "https://downloads.claude.ai/claude-code-releases/plugins/claude-plugins-official";

pub(super) fn cache(home: &Path) -> Result<tempfile::TempDir> {
    let path = home.join("plugins/reframe-cache");
    fs::create_dir_all(&path).map_err(|_| "Cannot create plugin cache")?;
    tempfile::Builder::new()
        .prefix("package-")
        .tempdir_in(store::local(&path)?)
        .map_err(|_| "Cannot stage plugin".into())
}

fn public(url: &str) -> Result<&str> {
    let rest = url.strip_prefix("https://").ok_or("Plugin source must use HTTPS")?;
    let host = rest.split('/').next().unwrap_or_default();
    if !web::domain(host)
        || rest.contains(['?', '#', '\\'])
        || rest.chars().any(|c| c.is_control() || c.is_whitespace())
        || rest.split('/').any(|p| p == "..")
    {
        return Err("Invalid public plugin source".into());
    }
    Ok(host)
}
fn fetch(url: &str, cancel: &Arc<AtomicBool>) -> Result<Vec<u8>> {
    public(url)?;
    let client = web::http::Client::search(cancel.clone(), false);
    let until = Instant::now() + Duration::from_secs(60);
    let response = client
        .exchange(url, &[], None, until)
        .map_err(|_| "Plugin source unavailable")?;
    if response.status() != 200 {
        return Err(format!("Plugin source returned {}", response.status()));
    }
    client.search_body(response, until)
}

fn safe_path(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 4096
        && !s.contains('\\')
        && s.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && !c.eq_ignore_ascii_case(".git")
                && files::normal_component(c.as_ref())
        })
}

fn text(bytes: &[u8]) -> Result<&str> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| "Invalid package text".into())
}

// bsdtar converts zip/tgz into an in-memory stream; it never extracts paths on disk.
// Only write regular files into a fresh private staging dir, with exclusive creation.
fn unpack(mut bytes: &[u8], prefix: &str, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut count = 0;
    while bytes.len() >= 512 {
        if cancel.load(Ordering::Acquire) {
            return Err("Plugin operation cancelled".into());
        }
        let (header, rest) = bytes.split_at(512);
        if header.iter().all(|b| *b == 0) {
            return if count == 0 {
                Err("Empty plugin package".into())
            } else {
                Ok(())
            };
        }
        let size = usize::from_str_radix(text(&header[124..136])?.trim(), 8).map_err(|_| "Invalid archive size")?;
        let data = rest.get(..size).ok_or("Truncated package")?;
        bytes = rest.get(size.next_multiple_of(512)..).ok_or("Incomplete archive")?;
        if header[156] == b'5' || header[156] == b'g' {
            continue;
        }
        if !matches!(header[156], 0 | b'0') {
            return Err("Unsupported package member (links are forbidden)".into());
        }
        let parent = text(&header[345..500])?;
        let leaf = text(&header[..100])?;
        let name = if parent.is_empty() {
            leaf.to_owned()
        } else {
            format!("{parent}/{leaf}")
        };
        let Some(rel) = name.strip_prefix(prefix) else { continue };
        if !safe_path(rel) || count >= 10000 {
            return Err("Unsafe or oversized package".into());
        }
        let file = dest.join(rel);
        fs::create_dir_all(file.parent().unwrap()).map_err(|_| "Cannot create package folder")?;
        fs::File::create_new(file)
            .and_then(|mut f| f.write_all(data))
            .map_err(|_| "Duplicate or unwritable package member")?;
        count += 1;
    }
    Err("Missing archive terminator".into())
}

fn archive(home: &Path, bytes: Vec<u8>, prefix: &str, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    let scratch = cache(home)?;
    fs::write(scratch.path().join("bundle"), bytes).map_err(|_| "Cannot stage archive")?;
    let tar = process::system_exe("System32/tar.exe").ok_or("Windows tar unavailable")?;
    let mut cmd = process::direct_command(scratch.path(), &tar)?;
    cmd.args(["-cf", "-", "--format", "ustar", "@bundle"]);
    unpack(&process::plugin_output(cmd, cancel, MAX)?, prefix, dest, cancel)
}

pub(super) fn mirror(home: &Path, dest: &Path, cancel: &Arc<AtomicBool>) -> Result<()> {
    let pointer = fetch(&format!("{MIRROR}/latest"), cancel)?;
    let sha = std::str::from_utf8(&pointer)
        .map_err(|_| "Invalid mirror pointer")?
        .trim();
    if !valid_sha(sha) {
        return Err("Invalid mirror revision".into());
    }
    archive(
        home,
        fetch(&format!("{MIRROR}/{sha}.zip"), cancel)?,
        "marketplaces/claude-plugins-official/",
        dest,
        cancel,
    )
}
fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// Validate before showing an approval: never forward unknown catalog fields or URL credentials.
pub(super) fn review(source: &Value) -> Result<Value> {
    if let Some(local) = source.as_str() {
        return local
            .strip_prefix("./")
            .filter(|p| safe_path(p))
            .map(|_| source.clone())
            .ok_or_else(|| "Invalid local source".into());
    }
    let fields: &[&str] = match source["source"].as_str() {
        Some("npm") => {
            public(source["registry"].as_str().unwrap_or("https://registry.npmjs.org"))?;
            if !source["package"]
                .as_str()
                .is_some_and(|p| p.trim_start_matches('@').split('/').all(token))
                || !token(source["version"].as_str().unwrap_or("latest"))
            {
                return Err("Invalid npm package or version".into());
            }
            &["source", "registry", "package", "version"]
        }
        Some("github" | "url" | "git-subdir") => {
            public(&git_url(source)?)?;
            if !source["ref"].as_str().unwrap_or("HEAD").split('/').all(token)
                || source.get("sha").is_some_and(|s| !s.as_str().is_some_and(valid_sha))
            {
                return Err("Invalid Git revision".into());
            }
            if source["source"] == "git-subdir"
                && !source["path"]
                    .as_str()
                    .is_some_and(|s| safe_path(s.trim_start_matches("./")))
            {
                return Err("Invalid plugin subdirectory".into());
            }
            match source["source"].as_str() {
                Some("github") => &["source", "repo", "ref", "sha"],
                Some("git-subdir") => &["source", "url", "ref", "sha", "path"],
                _ => &["source", "url", "ref", "sha"],
            }
        }
        Some("pip") => return Err("Python package plugins are not supported".into()),
        _ => return Err("Unsupported plugin source".into()),
    };
    let mut display = serde_json::json!({});
    for &k in fields {
        if let Some(value) = source.get(k) {
            if !value.is_string() {
                return Err("Expected a string source field".into());
            }
            display[k] = value.clone();
        }
    }
    Ok(display)
}

fn git_url(source: &Value) -> Result<String> {
    Ok(if source["source"] == "github" {
        format!(
            "https://github.com/{}",
            source["repo"].as_str().ok_or("Missing repository")?
        )
    } else {
        source["url"].as_str().ok_or("Missing Git URL")?.to_owned()
    })
}

fn git(home: &Path, workspace: &Path, source: &Value, dest: &Path, cancel: &AtomicBool) -> Result<()> {
    use std::net::ToSocketAddrs;
    let url = git_url(source)?;
    let host = public(&url)?;
    let addresses: Vec<_> = (host, 443)
        .to_socket_addrs()
        .map_err(|_| "Cannot resolve Git host")?
        .collect();
    if addresses.is_empty() || addresses.iter().any(|a| !web::http::public(a.ip())) {
        return Err("Expected a public Git host".into());
    }
    let ip = match addresses[0].ip() {
        std::net::IpAddr::V4(v) => v.to_string(),
        std::net::IpAddr::V6(v) => format!("[{v}]"),
    };
    let pin = format!("http.curloptResolve={host}:443:{ip}");
    let branch = source["ref"].as_str().unwrap_or("HEAD");
    if !branch.split('/').all(token) || branch.starts_with('-') {
        return Err("Invalid plugin revision".into());
    }
    let sha = source["sha"].as_str();
    if sha.is_some_and(|s| !valid_sha(s)) {
        return Err("Invalid pinned revision".into());
    }
    let prefix = if source["source"] == "git-subdir" {
        let dir = source["path"]
            .as_str()
            .ok_or("Missing plugin subdirectory")?
            .trim_start_matches("./");
        if !safe_path(dir) {
            return Err("Invalid package subdirectory".into());
        }
        format!("{dir}/")
    } else {
        String::new()
    };
    let exe = process::resolve(workspace, "git")?;
    let scratch = cache(home)?;
    let run = |args: &[&str]| {
        let mut cmd = process::direct_command(workspace, &exe)?;
        cmd.current_dir(scratch.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "NUL")
            .env("HOME", scratch.path())
            .env("USERPROFILE", scratch.path())
            .args([
                "-c",
                "credential.helper=",
                "-c",
                &pin,
                "-c",
                "http.followRedirects=false",
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
                "-c",
                "core.hooksPath=NUL",
            ])
            .args(args);
        process::plugin_output(cmd, cancel, MAX)
    };
    run(&["init", "--bare", "--template=", "."])?;
    run(&[
        "fetch",
        "--no-tags",
        "--depth=1",
        "--no-recurse-submodules",
        "--",
        &url,
        sha.unwrap_or(branch),
    ])?;
    let actual = run(&["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
    if sha.is_some_and(|s| !String::from_utf8_lossy(&actual).trim().eq_ignore_ascii_case(s)) {
        return Err("Unexpected plugin revision".into());
    }
    let body = run(&["archive", "--format=tar", "FETCH_HEAD"])?;
    unpack(&body, &prefix, dest, cancel)
}

fn npm(home: &Path, source: &Value, dest: &Path, cancel: &Arc<AtomicBool>) -> Result<()> {
    let registry = source["registry"]
        .as_str()
        .unwrap_or("https://registry.npmjs.org")
        .trim_end_matches('/');
    let package = source["package"].as_str().ok_or("Missing package name")?;
    let version = source["version"].as_str().unwrap_or("latest");
    if !package.trim_start_matches('@').split('/').all(token) || !token(version) {
        return Err("Invalid npm package or version".into());
    }
    let url = format!(
        "{}/{}/{}",
        registry,
        package.replace('/', "%2f").replace('@', "%40"),
        version
    );
    let metadata: Value = serde_json::from_slice(&fetch(&url, cancel)?).map_err(|_| "Invalid registry response")?;
    let tar = metadata["dist"]["tarball"].as_str().ok_or("Missing package URL")?;
    if public(tar)? != public(registry)? || metadata["name"] != package {
        return Err("Unexpected registry package or origin".into());
    }
    let bytes = fetch(tar, cancel)?;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use sha2::{Digest, Sha512};
    if metadata["dist"]["integrity"] != format!("sha512-{}", STANDARD.encode(Sha512::digest(&bytes))) {
        return Err("Package integrity mismatch".into());
    }
    archive(home, bytes, "package/", dest, cancel)
}

fn copy_tree(from: &Path, to: &Path, cancel: &AtomicBool) -> Result<()> {
    let mut remaining = MAX;
    let mut count = 0;
    let mut todo = vec![(from.to_owned(), to.to_owned())];
    while let Some((src, dst)) = todo.pop() {
        for entry in fs::read_dir(&src).map_err(|_| "Cannot read local plugin")? {
            count += 1;
            if count > 10000 || cancel.load(Ordering::Acquire) {
                return Err("Plugin copy too large or cancelled".into());
            }
            let entry = entry.map_err(|_| "Cannot enumerate plugin")?;
            let name = entry.file_name();
            if name.eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = files::existing(&src, Path::new(&name))?;
            let output = dst.join(name);
            if path.is_dir() {
                fs::create_dir(&output).map_err(|_| "Cannot stage directory")?;
                todo.push((path, output));
            } else {
                let bytes = files::bytes(&path, remaining)?;
                remaining -= bytes.len();
                fs::File::create_new(output)
                    .and_then(|mut f| f.write_all(&bytes))
                    .map_err(|_| "Cannot stage plugin file")?;
            }
        }
    }
    Ok(())
}

pub(super) fn obtain(
    home: &Path,
    workspace: &Path,
    base: &Path,
    source: &Value,
    dest: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    if let Some(local) = source.as_str() {
        let rel = local.strip_prefix("./").ok_or("Expected a relative plugin source")?;
        if !safe_path(rel) {
            return Err("Unsafe plugin source".into());
        }
        let dir = files::existing(base, &PathBuf::from(rel))?;
        if dest.starts_with(&dir) {
            return Err("Plugin contains its destination".into());
        }
        return copy_tree(&dir, dest, cancel);
    }
    match source["source"].as_str() {
        Some("npm") => npm(home, source, dest, cancel),
        Some("github" | "url" | "git-subdir") => git(home, workspace, source, dest, cancel),
        Some("pip") => Err("Python package plugins are not supported".into()),
        _ => Err("Unsupported plugin source".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_tar_converts_zip_and_package_without_running_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("package")).unwrap();
        fs::write(root.join("package/plugin.json"), b"{}").unwrap();
        let tar = process::system_exe("System32/tar.exe").unwrap();
        let cancel = AtomicBool::new(false);
        for name in ["source.zip", "source.tar.gz"] {
            let mut cmd = process::direct_command(root, &tar).unwrap();
            cmd.args(["-acf", name, "package"]);
            process::plugin_output(cmd, &cancel, MAX).unwrap();
            let dest = cache(root).unwrap();
            archive(
                root,
                fs::read(root.join(name)).unwrap(),
                "package/",
                dest.path(),
                &cancel,
            )
            .unwrap();
            assert_eq!(fs::read(dest.path().join("plugin.json")).unwrap(), b"{}");
        }
        assert!(review(&serde_json::json!({"source":"url","url":"https://user:example@invalid.example/a"})).is_err());
        assert!(review(&serde_json::json!("./../outside")).is_err());
    }
}
