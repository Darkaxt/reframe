//! Acquisition for approved catalogs only. See OpenClaude 2fb88b8 pluginLoader.ts and officialMarketplaceGcs.ts.
use super::{engine, store, token, Result};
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
                || !engine::valid_npm_version_spec(source["version"].as_str().unwrap_or("latest"))
            {
                return Err("Invalid npm package or version".into());
            }
            &["source", "registry", "package", "version"]
        }
        Some("github" | "url" | "git-subdir") => {
            let normalized = git_url(source)?;
            public(&normalized)?;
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
    if source["source"] == "git-subdir" {
        display["url"] = serde_json::json!(git_url(source)?);
    }
    Ok(display)
}

fn git_url(source: &Value) -> Result<String> {
    if source["source"] == "github" {
        return Ok(format!(
            "https://github.com/{}",
            source["repo"].as_str().ok_or("Missing repository")?
        ));
    }
    let raw = source["url"].as_str().ok_or("Missing Git URL")?;
    if source["source"] == "git-subdir" {
        if let Some((owner, repo)) = raw.split_once('/') {
            if !raw.contains("://") && !repo.contains('/') && token(owner) && token(repo) {
                return Ok(format!("https://github.com/{owner}/{repo}.git"));
            }
        }
    }
    Ok(raw.to_owned())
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
    npm_with(home, source, dest, cancel, |url| fetch(url, cancel))
}

fn npm_with(
    home: &Path,
    source: &Value,
    dest: &Path,
    cancel: &AtomicBool,
    mut get: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    let registry = source["registry"]
        .as_str()
        .unwrap_or("https://registry.npmjs.org")
        .trim_end_matches('/');
    let package = source["package"].as_str().ok_or("Missing package name")?;
    let version = source["version"].as_str().unwrap_or("latest").trim();
    if !package.trim_start_matches('@').split('/').all(token) || !engine::valid_npm_version_spec(version) {
        return Err("Invalid npm package or version".into());
    }
    let encoded_pkg = package.replace('/', "%2f").replace('@', "%40");
    let direct_endpoint =
        token(version) && !matches!(version, "x" | "X") && !version.contains(".x") && !version.contains(".X");
    let metadata: Value = if direct_endpoint {
        let url = format!("{registry}/{encoded_pkg}/{version}");
        serde_json::from_slice(&get(&url)?).map_err(|_| "Invalid registry response")?
    } else {
        let url = format!("{registry}/{encoded_pkg}");
        let packument: Value = serde_json::from_slice(&get(&url)?).map_err(|_| "Invalid registry response")?;
        let versions = packument["versions"]
            .as_object()
            .ok_or("Invalid registry package metadata")?;
        let selected = engine::select_npm_version(
            version,
            versions.keys().map(String::as_str),
            packument["dist-tags"].as_object(),
        )
        .ok_or("No npm version satisfies requested range")?;
        versions[selected].clone()
    };
    let tar = metadata["dist"]["tarball"].as_str().ok_or("Missing package URL")?;
    if public(tar)? != public(registry)? || metadata["name"] != package {
        return Err("Unexpected registry package or origin".into());
    }
    let bytes = get(tar)?;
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

    #[test]
    fn git_subdir_shorthand_normalizes_to_public_https_before_review() {
        let src = serde_json::json!({
            "source": "git-subdir",
            "url": "anthropics/my-monorepo",
            "path": "plugins/lsp-rust"
        });
        let reviewed = review(&src).unwrap();
        assert_eq!(reviewed["url"], "https://github.com/anthropics/my-monorepo.git");
        assert_eq!(reviewed["path"], "plugins/lsp-rust");
        assert!(review(&serde_json::json!({
            "source": "git-subdir",
            "url": "git@github.com:anthropics/my-monorepo.git",
            "path": "plugins/lsp-rust"
        }))
        .is_err());
    }

    #[test]
    fn npm_ranges_resolve_from_offline_packument_and_verify_integrity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("package")).unwrap();
        fs::write(root.join("package/plugin.json"), br#"{"name":"demo"}"#).unwrap();
        let tar = process::system_exe("System32/tar.exe").unwrap();
        let cancel = AtomicBool::new(false);
        let mut cmd = process::direct_command(root, &tar).unwrap();
        cmd.args(["-acf", "demo-1.4.2.tgz", "package"]);
        process::plugin_output(cmd, &cancel, MAX).unwrap();
        let tgz = fs::read(root.join("demo-1.4.2.tgz")).unwrap();
        use base64::{engine::general_purpose::STANDARD, Engine};
        use sha2::{Digest, Sha512};
        let integrity = format!("sha512-{}", STANDARD.encode(Sha512::digest(&tgz)));

        let src = serde_json::json!({
            "source": "npm",
            "package": "@scope/demo",
            "version": "^1.0.0"
        });
        assert!(review(&src).is_ok());
        assert!(review(&serde_json::json!({"source":"npm","package":"demo","version":"~2.1.0"})).is_ok());
        assert!(review(&serde_json::json!({"source":"npm","package":"demo","version":"^1.0.0?bad"})).is_err());

        let packument = serde_json::json!({
            "name": "@scope/demo",
            "dist-tags": { "latest": "2.0.0" },
            "versions": {
                "1.0.0": {
                    "name": "@scope/demo",
                    "dist": { "tarball": "https://registry.npmjs.org/@scope/demo/-/demo-1.0.0.tgz", "integrity": "sha512-wrong" }
                },
                "1.4.2": {
                    "name": "@scope/demo",
                    "dist": { "tarball": "https://registry.npmjs.org/@scope/demo/-/demo-1.4.2.tgz", "integrity": integrity }
                },
                "2.0.0": {
                    "name": "@scope/demo",
                    "dist": { "tarball": "https://registry.npmjs.org/@scope/demo/-/demo-2.0.0.tgz", "integrity": "sha512-wrong" }
                }
            }
        });
        let dest = cache(root).unwrap();
        let mut fetched = Vec::new();
        npm_with(root, &src, dest.path(), &cancel, |url| {
            fetched.push(url.to_owned());
            if url == "https://registry.npmjs.org/%40scope%2fdemo" {
                Ok(serde_json::to_vec(&packument).unwrap())
            } else if url == "https://registry.npmjs.org/@scope/demo/-/demo-1.4.2.tgz" {
                Ok(tgz.clone())
            } else {
                Err(format!("unexpected url {url}"))
            }
        })
        .unwrap();
        assert_eq!(
            fetched,
            vec![
                "https://registry.npmjs.org/%40scope%2fdemo",
                "https://registry.npmjs.org/@scope/demo/-/demo-1.4.2.tgz"
            ]
        );
        assert_eq!(
            fs::read_to_string(dest.path().join("plugin.json")).unwrap(),
            r#"{"name":"demo"}"#
        );
    }
}
