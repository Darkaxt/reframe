//! Best-effort shell output filtering inspired by Twigpine/OpenClaude #2711 and #2725.
//! Applies before tool hooks and transcript capture. Not a substitute for approval.
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn output(text: &str) -> String {
    // Never use a generic long-string matcher: hashes, paths and source are common results.
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)-----BEGIN [A-Z0-9_ -]{0,100}PRIVATE KEY(?: BLOCK)?-----.*?(?:-----END [A-Z0-9_ -]{0,100}PRIVATE KEY(?: BLOCK)?-----|\z)").unwrap()
    });
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?ix)
        \b(?:[a-z0-9]+_)*(?:secret|token|password|passwd|passphrase|api_?key|private_key|access_key|credentials?|_authToken)["']?[\t\x20]*[:=][\t\x20]*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)
        |\b(?:[a-z][a-z0-9+.\-]*://)[^\s/@:]*:[^\s/]+@
        |\b(?:bearer[\t\x20]+|gh[pousr]_|github_pat_|sk-|xox[baprs]-|AIza)[a-z0-9_./+\-=]{8,}
    "#).unwrap()
    });
    let clean = KEY.replace_all(text, "[REDACTED by Reframe]");
    SECRET.replace_all(&clean, "[REDACTED by Reframe]").into_owned()
}

pub(super) fn tail(stream: &str, limit: usize) -> String {
    let text = output(stream);
    if text.len() <= limit {
        return text;
    }
    let offset = text.ceil_char_boundary(text.len() - limit);
    format!("[earlier bytes omitted]\n{}", &text[offset..])
}

#[cfg(test)]
#[test]
fn hide_synthetic_values_not_commit_hashes() {
    let result=output("DB_PASSWORD='fixture value'\nhttps://user:fixture@invalid/\n-----BEGIN PRIVATE KEY-----\nfixture\n-----END PRIVATE KEY-----\nBearer fixture12345\n2fb88b8f9820f2cb2a3fc3389091feb118ca4e78");
    assert!(!result.contains("fixture") && result.contains("2fb88b8f9820f2cb2a3fc3389091feb118ca4e78"));
}
