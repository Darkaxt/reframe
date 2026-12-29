//! Which pages a thread's client may not open in the user's browser: those that sell something (issue #989). The page
//! gate (`page-gate\rundll32.exe`, reframe-host's src/bin/page-gate.rs) comes first in the PATH of a thread's
//! processes and asks here about its arguments. An address that is not listed opens.
//!
//! How the clients open a page, read from their programs in December 2026:
//! - agy (Gemini): `rundll32 url.dll,FileProtocolHandler <address>`, the bare name, looked up in PATH (Go's os/exec),
//!   for its credits, upgrade and limit pages and for sign-in. Only an editor's sign-in uses System32's full path.
//! - Claude Code (Claude and ChatGPT threads): `rundll32 url,OpenURL <address>`, the bare name.

use std::fs;
use std::path::Path;

use serde_json::json;

use crate::hook_post::{decode_uri_component, post};
use crate::host_log;

/// The hook event that tells reframe of a page that was not opened: `{ url, page }`.
pub const SALES_PAGE_EVENT: &str = "SalesPage";
/// Names the file with the hook's address and token, a line each. Not in the environment itself, which tools print.
pub const GATE_VARIABLE: &str = "REFRAME_PAGES";
/// The gate's folder beside the host's executable. Nothing else is in it, as it goes into PATH.
pub const GATE_FOLDER: &str = "page-gate";
pub const GATE_EXE: &str = "rundll32.exe";

/// The pages that sell something: host (without `www.`), and paths with everything under them.
const SALES_PAGES: [(&str, &[&str]); 14] = [
    (
        "one.google.com",
        &[
            "/ai",
            "/plans",
            "/explore-plan",
            "/about/plans",
            "/about/google-ai-plans",
        ],
    ),
    ("antigravity.google", &["/g1-credits", "/pricing"]),
    ("gemini.google", &["/subscriptions"]),
    ("ai.studio", &["/billing"]),
    ("aistudio.google.com", &["/billing"]),
    (
        "claude.ai",
        &["/upgrade", "/settings/billing", "/admin-settings/billing", "/pricing"],
    ),
    ("claude.com", &["/pricing"]),
    ("anthropic.com", &["/pricing"]),
    (
        "platform.claude.com",
        &["/spending/billing", "/settings/billing", "/settings/plans"],
    ),
    ("console.anthropic.com", &["/settings/billing", "/settings/plans"]),
    ("chatgpt.com", &["/pricing", "/explore/plus", "/explore/pro"]),
    ("openai.com", &["/pricing", "/chatgpt/pricing", "/api/pricing"]),
    (
        "platform.openai.com",
        &["/settings/organization/billing", "/account/billing"],
    ),
    ("pay.openai.com", &["/"]),
];

/// A page that sells something, as a client asked for it.
#[derive(Debug, PartialEq)]
pub struct SalesPage {
    /// The whole address, for the user who wants it open.
    pub address: String,
    /// Its host and path, which name it: without the query, where clients put the account's email.
    pub page: String,
}

/// The sales page that a rundll32 with these arguments would open; None for everything else.
pub fn asked_for(arguments: &str) -> Option<SalesPage> {
    let address = opened_address(arguments)?;
    let page = sales_page(&address)?;
    Some(SalesPage { address, page })
}

/// Whether a rundll32 with these arguments would open a sales page and reframe was told of it instead, through the hook
/// server that `file` names. A sales page it could not be told of leaves a line in the host's log: the page opens.
pub fn told(arguments: &str, file: &Path) -> bool {
    let Some(asked) = asked_for(arguments) else {
        return false;
    };
    let Err(why) = tell(file, &asked) else {
        return true;
    };
    // The file is `<profile>\hooks\<session id>-pages.txt`, the log in `<profile>\ptyhost`. Never the page itself: its
    // address can name the account.
    if let Some(profile) = file.parent().and_then(Path::parent) {
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let thread = name.strip_suffix("-pages.txt").unwrap_or_default();
        let details = json!({ "sessionId": thread, "reason": why });
        host_log::append(
            &profile.join("ptyhost"),
            std::process::id(),
            "sales page opened",
            details,
        );
    }
    false
}

/// Tells reframe of the page, or why it could not be told: in a few words, without the page or the file.
fn tell(file: &Path, asked: &SalesPage) -> Result<(), String> {
    let text = fs::read_to_string(file).map_err(|e| format!("the gate's file cannot be read: {}", e.kind()))?;
    let mut lines = text.lines();
    let (Some(url), Some(token)) = (lines.next(), lines.next()) else {
        return Err("the gate's file is incomplete".into());
    };
    let body = json!({ "url": asked.address, "page": asked.page }).to_string();
    match post(url, token, body.as_bytes()) {
        Ok(true) => Ok(()),
        Ok(false) => Err("Reframe did not take it".into()),
        Err(e) => Err(format!("Reframe cannot be reached: {}", e.kind())),
    }
}

/// The address in `url.dll,FileProtocolHandler <address>` or `url,OpenURL <address>`, quoted or not.
fn opened_address(arguments: &str) -> Option<String> {
    let plain = arguments.replace('"', "");
    let (library, call) = plain.split_once(',')?;
    let library = library.trim().rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    let (entry, address) = call.trim_start().split_once(char::is_whitespace)?;
    let opens = ["fileprotocolhandler", "fileprotocolhandlera", "openurl", "openurla"];
    (matches!(library.as_str(), "url" | "url.dll") && opens.contains(&entry.to_ascii_lowercase().as_str()))
        .then(|| address.trim().to_owned())
}

/// The listed page of a web address, as `host/path`.
fn sales_page(address: &str) -> Option<String> {
    let (host, path, query) = parts(address)?;
    if host == "accounts.google.com" {
        // Google's account chooser and sign-in in front of a page: what follows it decides. A client's own sign-in
        // has no `continue`.
        let next = query.split('&').find_map(|p| p.strip_prefix("continue="))?;
        return sales_page(&decode_uri_component(next)?);
    }
    let path = without_account(&path);
    let (_, sold) = SALES_PAGES.iter().find(|(listed, _)| *listed == host)?;
    let under = |prefix: &str| {
        path.strip_prefix(prefix.trim_end_matches('/'))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    sold.iter()
        .any(|prefix| under(prefix))
        .then(|| format!("{host}{}", path.trim_end_matches('/')))
}

/// Host (lower case, without `www.`, user info and port), path (lower case) and query of an http(s) address.
fn parts(address: &str) -> Option<(String, String, &str)> {
    let (scheme, rest) = address.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let rest = rest.split('#').next()?;
    let (place, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, path) = place.split_at(place.find(['/', '\\']).unwrap_or(place.len()));
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").map(str::to_owned).unwrap_or(host);
    Some((host, path.replace('\\', "/").to_ascii_lowercase(), query))
}

/// Google puts the browser's account first: `/u/1/ai` is `/ai`.
fn without_account(path: &str) -> &str {
    let Some(rest) = path.strip_prefix("/u/") else {
        return path;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && rest[digits..].starts_with('/') {
        &rest[digits..]
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;
    use crate::testdir::TestDir;

    fn page(arguments: &str) -> Option<String> {
        asked_for(arguments).map(|asked| asked.page)
    }

    #[test]
    fn the_clients_sales_pages_are_known_in_their_own_call_forms() {
        for (arguments, expected) in [
            // agy: /credits, /upgrade and the menu at a limit.
            (
                " url.dll,FileProtocolHandler https://antigravity.google/g1-credits?utm_source=antigravity&email=sam%40example.com",
                "antigravity.google/g1-credits",
            ),
            (
                "url.dll,FileProtocolHandler https://one.google.com/ai/credits?utm_campaign=cli",
                "one.google.com/ai/credits",
            ),
            // Behind Google's account chooser, once more behind its sign-in, and with an account chosen.
            (
                "url.dll,FileProtocolHandler https://accounts.google.com/AccountChooser?Email=sam%40example.com&continue=https%3A%2F%2Fone.google.com%2Fai%3Fg1%3Dx",
                "one.google.com/ai",
            ),
            (
                "url.dll,FileProtocolHandler https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Faccounts.google.com%2FAccountChooser%3Fcontinue%3Dhttps%253A%252F%252Fone.google.com%252Fai",
                "one.google.com/ai",
            ),
            (
                "url.dll,FileProtocolHandler https://one.google.com/u/1/ai/",
                "one.google.com/ai",
            ),
            // Claude Code.
            ("  url,OpenURL https://claude.ai/upgrade", "claude.ai/upgrade"),
            ("url,OpenURL \"https://claude.ai/upgrade/max?from=cli\"", "claude.ai/upgrade/max"),
            (
                "\"url,OpenURL\" \"https://claude.ai/admin-settings/billing\"",
                "claude.ai/admin-settings/billing",
            ),
            (
                "C:\\Windows\\System32\\URL.dll,openurl HTTPS://www.Claude.ai:443/Settings/Billing#plan",
                "claude.ai/settings/billing",
            ),
        ] {
            assert_eq!(page(arguments).as_deref(), Some(expected), "{arguments}");
        }
        let asked = asked_for("url,OpenURL https://claude.ai/upgrade?from=cli").unwrap();
        assert_eq!(asked.address, "https://claude.ai/upgrade?from=cli");
    }

    #[test]
    fn everything_else_opens() {
        for arguments in [
            // Sign-in, also one that comes back to a local address.
            "url.dll,FileProtocolHandler https://accounts.google.com/o/oauth2/auth?client_id=x&redirect_uri=http%3A%2F%2Flocalhost%3A4711%2Fcb",
            "url.dll,FileProtocolHandler https://accounts.google.com/AccountChooser?continue=https%3A%2F%2Fantigravity.google%2Fauth",
            "url,OpenURL https://claude.ai/oauth/authorize?code=true&next=https://claude.ai/upgrade",
            "url,OpenURL https://claude.com/cai/oauth/authorize?client_id=x",
            // Documentation, usage, a pull request, a local address.
            "url.dll,FileProtocolHandler https://antigravity.google/docs/plans",
            "url.dll,FileProtocolHandler https://ai.google.dev/gemini-api/docs/billing",
            "url,OpenURL https://claude.ai/settings/usage?from=cc_cli_limit_message",
            "url,OpenURL https://github.com/a/b/pull/1?claude.ai/upgrade",
            "url,OpenURL http://localhost:3000/pricing",
            // Names that only look alike.
            "url,OpenURL https://claude.ai/upgrades",
            "url,OpenURL https://claude.ai.example.com/upgrade",
            "url,OpenURL https://claude.ai@example.com/upgrade",
            "url,OpenURL https://example.com/https://claude.ai/upgrade",
            "url,OpenURL claude://claude.ai/upgrade",
            // Other uses of rundll32, and broken ones.
            "shell32.dll,Control_RunDLL https://claude.ai/upgrade",
            "user32.dll,LockWorkStation",
            "url,PrintHTML https://claude.ai/upgrade",
            "url,OpenURL",
            "https://claude.ai/upgrade",
            "",
        ] {
            assert_eq!(page(arguments), None, "{arguments}");
        }
    }

    /// Nobody to tell: the caller opens the page as before, and the log says why, without the page.
    #[test]
    fn a_page_nobody_can_be_told_of_is_not_taken() {
        let dir = TestDir::new();
        let (hooks, logs) = (dir.path().join("hooks"), dir.path().join("ptyhost"));
        fs::create_dir_all(&hooks).unwrap();
        fs::create_dir_all(&logs).unwrap();
        let file = hooks.join("s1-pages.txt");
        let sold = "url,OpenURL https://claude.ai/upgrade?email=sam%40example.com";
        let opened = |arguments: &str| {
            assert!(!told(arguments, &file));
            let log = fs::read_to_string(logs.join("host.log")).unwrap_or_default();
            let _ = fs::remove_file(logs.join("host.log"));
            assert!(
                !log.contains("claude.ai") && !log.contains("sam") && !log.contains("tok"),
                "{log}"
            );
            log
        };
        let reason = |log: String| {
            assert_eq!(log.lines().count(), 1, "{log}");
            let line: serde_json::Value = serde_json::from_str(&log).unwrap();
            assert_eq!(line["message"], "sales page opened");
            assert_eq!(line["sessionId"], "s1");
            line["reason"].as_str().unwrap().to_owned()
        };
        assert!(reason(opened(sold)).starts_with("the gate's file cannot be read: "));
        fs::write(&file, "http://127.0.0.1:1/hook/s/SalesPage").unwrap();
        assert_eq!(reason(opened(sold)), "the gate's file is incomplete");
        let gone = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = gone.local_addr().unwrap().port();
        drop(gone);
        fs::write(&file, format!("http://127.0.0.1:{port}/hook/s/SalesPage\ntok\n")).unwrap();
        assert!(reason(opened(sold)).starts_with("Reframe cannot be reached: "));
        // Another host's token: its hook server answers, but not with a 200.
        let refusing = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = refusing.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = refusing.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 1024];
            while !seen.ends_with(b"}") {
                let n = stream.read(&mut chunk).unwrap();
                seen.extend_from_slice(&chunk[..n]);
            }
            stream
                .write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")
                .unwrap();
        });
        fs::write(&file, format!("http://127.0.0.1:{port}/hook/s/SalesPage\ntok\n")).unwrap();
        assert_eq!(reason(opened(sold)), "Reframe did not take it");
        server.join().unwrap();
        // An ordinary link is not logged.
        assert_eq!(opened("url,OpenURL https://claude.ai/settings/usage"), "");
    }
}
