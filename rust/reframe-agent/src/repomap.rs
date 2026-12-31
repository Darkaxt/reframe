//! OpenClaude RepoMapTool, commands/repomap and context/repoMap @ https://github.com/Twigpine/openclaude/tree/2fb88b8/src
mod extract;
mod rank;
mod render;
use crate::{export, files, process};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

struct FileTags {
    path: String,
    tags: Vec<Tag>,
}
struct Tag {
    name: String,
    definition: bool,
    line: usize,
    signature: String,
}
struct Entry {
    key: [u8; 32],
    rendered: String,
    tokens: usize,
    count: usize,
}
#[derive(Default, Clone)]
pub(crate) struct Cache(Arc<Mutex<VecDeque<Entry>>>);

fn active(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("RepoMap cancelled".into())
    } else {
        Ok(())
    }
}
pub fn schema() -> Value {
    json!({"name":"RepoMap","description":"Rank source files in this workspace by symbol references and show definition lines. Focus on relative files, directories or exact symbols. Default 1024 tokens. Reads source without granting edit access.","input_schema":{"type":"object","properties":{"max_tokens":{"type":"integer","minimum":256,"maximum":16384},"focus_files":{"type":"array","items":{"type":"string"}},"focus_symbols":{"type":"array","items":{"type":"string"}}},"additionalProperties":false}})
}
const USAGE: &str =
    "Usage: /repomap [--tokens 256..16384] [--focus PATH] [--focus-symbols NAME] [--invalidate] [--stats]";
pub fn command(args: &str) -> Result<Value, String> {
    let mut args = export::tokenize(args)
        .map_err(|_| format!("Unterminated quote. {USAGE}"))?
        .into_iter();
    let mut input = json!({"max_tokens":2048,"focus_files":[],"focus_symbols":[]});
    while let Some((arg, _)) = args.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(k, v)| (k, Some(v.to_owned())));
        if matches!(flag, "--stats" | "--invalidate") {
            if inline.is_some() {
                return Err(format!("{flag} takes no value. {USAGE}"));
            }
            input[&flag[2..]] = json!(true);
            continue;
        }
        if !matches!(flag, "--tokens" | "--focus" | "--focus-symbols") {
            return Err(format!("Unknown argument {flag:?}. {USAGE}"));
        }
        let val = inline
            .or_else(|| args.next().map(|a| a.0))
            .filter(|v| {
                !v.is_empty()
                    && !v.starts_with("--")
                    && !matches!(v.as_str(), "&&" | "||" | ";" | "|" | "&" | "<" | ">")
            })
            .ok_or_else(|| format!("{flag} expects a value. {USAGE}"))?;
        if flag == "--tokens" {
            let n = val
                .parse::<usize>()
                .ok()
                .filter(|n| (256..=16384).contains(n) && val.bytes().all(|c| c.is_ascii_digit()))
                .ok_or_else(|| format!("--tokens expects a whole number between 256 and 16384. {USAGE}"))?;
            input["max_tokens"] = json!(n);
        } else {
            input[if flag == "--focus" {
                "focus_files"
            } else {
                "focus_symbols"
            }]
            .as_array_mut()
            .unwrap()
            .push(json!(val));
        }
    }
    Ok(input)
}
fn strings(value: &Value) -> Result<Vec<String>, String> {
    if value.is_null() {
        return Ok(vec![]);
    }
    value
        .as_array()
        .filter(|a| a.len() <= 256)
        .ok_or("Expected up to 256 focus values")?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| s.len() <= 1024)
                .map(str::to_owned)
                .ok_or_else(|| "Invalid focus string".into())
        })
        .collect()
}
/// `rank` compares names relative to the workspace; a focus path starts in the current directory.
fn focus_names(at: files::At<'_>, focus: Vec<String>) -> Result<Vec<String>, String> {
    if at.cwd == at.boundary {
        return Ok(focus);
    }
    let base = files::At::root(at.boundary).existing(Path::new(""))?;
    let resolve = |raw: String| -> Result<String, String> {
        let path = at
            .existing(Path::new(raw.trim()))
            .map_err(|e| format!("Focus path {raw:?}: {e}"))?;
        let name = path
            .strip_prefix(&base)
            .map_err(|_| "Focus path is outside the workspace")?;
        Ok(name.to_str().ok_or("Non-Unicode focus path")?.replace('\\', "/"))
    };
    focus.into_iter().map(resolve).collect()
}

impl Cache {
    pub fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    /// Maps the whole workspace. Paths go in and come out relative to the current directory.
    pub fn run(&self, at: files::At<'_>, input: &Value, cancel: &AtomicBool, local: bool) -> Result<String, String> {
        active(cancel)?;
        let start = Instant::now();
        let keys = input.as_object().ok_or("Expected RepoMap options")?.keys();
        for k in keys {
            if !(matches!(k.as_str(), "max_tokens" | "focus_files" | "focus_symbols")
                || local && matches!(k.as_str(), "stats" | "invalidate"))
            {
                return Err("Unknown RepoMap option".into());
            }
        }
        let max = if input["max_tokens"].is_null() {
            1024
        } else {
            input["max_tokens"]
                .as_u64()
                .filter(|n| (256..=16384).contains(n))
                .ok_or("Expected 256..16384 tokens")? as usize
        };
        let mut focus = strings(&input["focus_files"])?;
        let symbols: HashSet<_> = strings(&input["focus_symbols"])?.into_iter().collect();
        let invalidate = input["invalidate"] == true;
        let cache = || self.0.lock().map_err(|_| "Map cache unavailable");
        if input["stats"] == true {
            return Ok(format!(
                "Repository map cache stats:\nStorage: open session (memory only)\nCached entries: {}",
                cache()?.len()
            ));
        }
        if invalidate {
            cache()?.clear();
        }
        focus = focus_names(at, focus)?;
        // Fingerprint approved bytes, not just timestamps. Keep only rendered sections
        // across turns; no source or syntax tree stays resident in an idle session.
        let mut hash = Sha256::new();
        let scope = (at.boundary, at.cwd, max, &focus, &input["focus_symbols"]);
        hash.update(serde_json::to_vec(&scope).map_err(|e| e.to_string())?);
        let mut sources = Vec::new();
        let mut skipped = 0;
        let mut bytes = 0;
        for path in process::repo_paths(at, cancel)? {
            active(cancel)?;
            let Some(lang) = extract::grammar(&path) else { continue };
            let Ok(source) = files::read_text_at(at, &at.boundary.join(&path)) else {
                skipped += 1;
                continue;
            };
            bytes += source.len();
            if bytes > 32 * 1024 * 1024 || sources.len() >= 10_000 {
                return Err("RepoMap exceeds 32 MiB or 10,000 source files".into());
            }
            for field in [&path, &source] {
                hash.update(field.len().to_le_bytes());
                hash.update(field.as_bytes());
            }
            sources.push((path, lang, source));
        }
        let total = sources.len() + skipped;
        let key: [u8; 32] = hash.finalize().into();
        let format_result = |entry: &Entry, hit: bool| {
            let time = start.elapsed().as_millis();
            let mut s = format!("Repository map: {} files ranked ({total} total)", entry.count);
            if local {
                s += &format!(" | Tokens: {} | Time: {time}ms | Cache hit: {hit}", entry.tokens);
            } else {
                s += &format!(", {} tokens ", entry.tokens);
                if hit {
                    s += "(cached)";
                } else {
                    s += &format!("(built in {time}ms)");
                }
            }
            if invalidate {
                s += "\nCache invalidated and rebuilt.";
            }
            if skipped > 0 {
                s += &format!("\nSkipped {skipped} unreadable, unsafe, oversized or non-text files.");
            }
            s += "\n\n";
            s += &entry.rendered;
            s
        };
        if let Some(entry) = cache()?.iter().find(|e| e.key == key) {
            return Ok(format_result(entry, true));
        }
        let mut parsers = HashMap::new();
        let mut files = Vec::new();
        let mut remaining = 24 * 1024 * 1024;
        for (path, lang, source) in sources {
            active(cancel)?;
            let parser = match parsers.entry(lang) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(extract::Extractor::new(lang)?),
            };
            let tags = parser.tags(&source, &mut remaining, cancel)?;
            if tags.iter().any(|t| t.definition && symbols.contains(&t.name)) {
                focus.push(path.clone());
            }
            files.push(FileTags { path, tags });
        }
        drop(parsers);
        let ranked = rank::rank(&files, &focus, cancel)?;
        let names = at.names()?;
        for file in &mut files {
            file.path = names(&file.path);
        }
        let (rendered, tokens, count) = render::render(&files, &ranked, max);
        active(cancel)?;
        let entry = Entry {
            key,
            rendered,
            tokens,
            count,
        };
        let result = format_result(&entry, false);
        let mut entries = cache()?;
        if entries.len() >= 20 {
            entries.pop_front();
        }
        entries.push_back(entry);
        Ok(result)
    }
}

#[test]
fn symbol_focus_and_cache_follow_source_bytes() {
    for arg in [
        "--tokens 4096abc",
        "--tokens 255",
        "--stats=yes",
        "--focus &&",
        "--unknown",
    ] {
        assert!(command(arg).is_err());
    }
    let input = command("--focus 'some dir' --tokens=256 --focus-symbols Hero").unwrap();
    assert_eq!(input["focus_files"][0], "some dir");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(root.join("a.ts"), "export function Useful() {}").unwrap();
    std::fs::write(root.join("b.ts"), "export function Hero() {}").unwrap();
    let cache = Cache::default();
    let at = files::At::root(root);
    let run = || cache.run(at, &input, &AtomicBool::new(false), true).unwrap();
    assert!(run().contains("false\n\nb.ts:"));
    assert!(run().contains("Cache hit: true"));
    std::fs::write(root.join("b.ts"), "export function Zero() {}").unwrap();
    assert!(run().contains("false\n\na.ts:"));
    assert!(cache
        .run(at, &command("--invalidate").unwrap(), &AtomicBool::new(false), true)
        .unwrap()
        .contains("Cache invalidated and rebuilt"));
}

#[test]
fn a_subdirectory_maps_the_whole_workspace_with_its_own_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for folder in ["app", "lib", "clone/.git"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join("app/a.ts"), "export function Useful() {}").unwrap();
    std::fs::write(root.join("lib/b.ts"), "export function Hero() {}").unwrap();
    std::fs::write(root.join("clone/c.ts"), "export function Foreign() {}").unwrap();
    let cwd = root.join("app");
    let at = files::At {
        cwd: &cwd,
        boundary: root,
    };
    let cancel = AtomicBool::new(false);
    let run = |focus: &str| Cache::default().run(at, &json!({"focus_files":[focus]}), &cancel, false);
    let map = run("../lib").unwrap();
    assert!(map.contains("\n\n../lib/b.ts:") && map.contains("\na.ts:"), "{map}");
    assert!(!map.contains("Foreign"));
    assert!(run("a.ts").unwrap().contains("\n\na.ts:"));
    for outside in ["../..", "../clone", "lib"] {
        assert!(run(outside).is_err(), "{outside}");
    }
}
