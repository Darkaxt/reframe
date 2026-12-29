//! The page gate in a thread's environment (pages.rs): its folder first in PATH, and where it tells reframe of a page
//! it did not open. Not in WSL: a client there opens pages with the distribution's own programs, which a Windows
//! program cannot stand in for, and reaches no hook server (its hooks are not relayed either) to tell of them.

use serde_json::{json, Value};

use super::{encode_uri_component, win32_join, Env, PlanFs};
use crate::pages::{GATE_EXE, GATE_FOLDER, GATE_VARIABLE, SALES_PAGE_EVENT};

/// Puts the gate beside `relay` (the host's executable) into `env`; the file to write for it. Without the gate the
/// thread starts as before, with a warning for the log.
pub(super) fn add(
    env: &mut Env,
    relay: Option<&str>,
    (settings_dir, id): (&str, &str),
    (port, token): (u64, &str),
    fs: &dyn PlanFs,
    warnings: &mut Vec<String>,
) -> Option<Value> {
    let (home, _) = relay?.rsplit_once(['\\', '/'])?;
    let folder = win32_join(&[home, GATE_FOLDER]);
    let exe = win32_join(&[&folder, GATE_EXE]);
    if !fs.is_file(&exe) {
        warnings.push(format!("sales pages open as before: {exe} is missing"));
        return None;
    }
    let key = env
        .keys()
        .find(|k| k.eq_ignore_ascii_case("PATH"))
        .cloned()
        .unwrap_or_else(|| "PATH".into());
    let mut path = folder;
    // Without that of a thread reframe itself was started from.
    let inherited = env.get(&key).and_then(Value::as_str).unwrap_or("");
    for dir in inherited.split(';').filter(|dir| !is_gate(dir)) {
        path.push(';');
        path.push_str(dir);
    }
    env.insert(key, json!(path));
    let file = win32_join(&[settings_dir, &format!("{id}-pages.txt")]);
    env.insert(GATE_VARIABLE.into(), json!(file));
    let url = format!(
        "http://127.0.0.1:{port}/hook/{}/{SALES_PAGE_EVENT}",
        encode_uri_component(id)
    );
    Some(json!({ "file": file, "content": format!("{url}\n{token}\n") }))
}

fn is_gate(dir: &str) -> bool {
    let dir = dir.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    dir.rsplit(['\\', '/'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(GATE_FOLDER))
}

#[cfg(test)]
mod tests {
    use super::super::{agy_transcript, spawn_plan, tests::FixtureFs};
    use super::*;

    const GATE: &str = "C:\\h\\page-gate\\rundll32.exe";
    const AGY: &str = "C:\\w\\agy.exe";
    const CLAUDE: &str = "C:\\w\\claude.exe";

    fn plan(provider: &str, mode: &str, path: (&str, &str), gate: bool) -> Value {
        let input = json!({
            "session": { "id": "s 1", "claudeSessionId": "c1", "cwd": "D:\\p", "launch": { "provider": provider }, "used": mode == "resume" },
            "mode": mode, "env": { "USERPROFILE": "C:\\u", path.0: path.1 },
            "claudeHome": "C:\\u\\.claude", "settingsDir": "D:\\r\\hooks", "hooks": { "port": 4100, "token": "tok" },
            "statusLineRelay": "C:\\h\\reframe-host.exe",
        });
        let transcript = agy_transcript("C:\\u\\.gemini\\antigravity-cli", "c1");
        let mut files = json!({ AGY: "", CLAUDE: "", transcript: "" });
        if gate {
            files[GATE] = json!("");
        }
        let disk = json!({ "files": files, "dirs": ["D:\\p"], "transcripts": [["C:\\u\\.claude", "c1"]] });
        spawn_plan(&input, &FixtureFs(disk)).unwrap()
    }

    fn written(plan: &Value) -> Option<&Value> {
        plan["files"]
            .as_array()?
            .iter()
            .find(|f| f["file"] == json!("D:\\r\\hooks\\s 1-pages.txt"))
    }

    #[test]
    fn every_windows_thread_has_the_gate_first_in_its_path() {
        for provider in ["gemini", "anthropic", "chatgpt"] {
            for mode in ["new", "resume"] {
                let path = "C:\\w;\"C:\\a b\";;C:\\old\\Page-Gate\\;C:\\Windows\\System32";
                let plan = plan(provider, mode, ("Path", path), true);
                assert_eq!(plan["ok"], json!(true), "{provider} {mode}: {plan}");
                assert_eq!(
                    plan["env"]["Path"],
                    json!("C:\\h\\page-gate;C:\\w;\"C:\\a b\";;C:\\Windows\\System32"),
                    "{provider} {mode}"
                );
                assert!(plan["env"].get("PATH").is_none());
                assert_eq!(plan["env"][GATE_VARIABLE], json!("D:\\r\\hooks\\s 1-pages.txt"));
                assert_eq!(
                    written(&plan).unwrap()["content"],
                    json!("http://127.0.0.1:4100/hook/s%201/SalesPage\ntok\n")
                );
                assert_eq!(plan["warnings"], json!([]), "{provider} {mode}");
            }
        }
    }

    #[test]
    fn without_the_gate_a_thread_starts_as_before_and_the_log_says_so() {
        for provider in ["gemini", "anthropic", "chatgpt"] {
            let plan = plan(provider, "new", ("PATH", "C:\\w"), false);
            assert_eq!(plan["ok"], json!(true), "{provider}");
            assert_eq!(plan["env"]["PATH"], json!("C:\\w"));
            assert!(plan["env"].get(GATE_VARIABLE).is_none() && written(&plan).is_none());
            let warning = plan["warnings"][0].as_str().unwrap();
            assert!(warning.contains(GATE) && warning.contains("missing"), "{warning}");
        }
    }
}
