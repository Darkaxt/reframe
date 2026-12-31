//! Best-effort shell output filtering inspired by Twigpine/OpenClaude #2711 and #2725.
//! Applies before tool hooks and transcript capture. Not a substitute for approval.
use regex::{Captures, Regex};
use serde_json::Value;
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

const HIDDEN: &str = "[hidden]";

/// Text that a shell could run must stay visible in an approval, whatever it is called.
fn inert(text: &str) -> bool {
    !text.contains(['$', '`', '(', ')', ';', '|', '&', '<', '>', '\r', '\n'])
}

fn mask(pattern: &Regex, text: &str) -> String {
    pattern
        .replace_all(text, |c: &Captures| {
            if inert(&c["value"]) {
                format!("{}{HIDDEN}{}", &c["name"], c.name("end").map_or("", |m| m.as_str()))
            } else {
                c[0].to_owned()
            }
        })
        .into_owned()
}

/// User information and query values in addresses. The host and path stay for review.
pub(super) fn url(text: &str) -> String {
    static USER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?P<name>\b[a-z][a-z0-9+.\-]*://)(?P<value>[^\s/?\#"'<>]*)(?P<end>@)"#).unwrap()
    });
    static QUERY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\b[a-z][a-z0-9+.\-]*://[^\s"'<>?]*\?[^\s"'<>]*"#).unwrap());
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?P<name>[?&][^=&\s]*=)(?P<value>[^&\s\#]+)"#).unwrap());
    QUERY
        .replace_all(&mask(&USER, text), |c: &Captures| mask(&FIELD, &c[0]))
        .into_owned()
}

fn secret_name(name: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:secret|token|passw(?:or)?d|passphrase|api[_-]?key|private[_-]?key|access[_-]?key|credential|authorization|cookie)")
            .unwrap()
    });
    NAME.is_match(name)
}

fn shown(text: &str) -> String {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ix)(?P<name>\b(?:(?:proxy-)?authorization|(?:set-)?cookie|[a-z0-9\-]*(?:api-?key|token|secret))\s*:\s*)
            (?P<value>(?:(?:bearer|basic|token|digest)\s+)?[^\s"';]+)"#,
        )
        .unwrap()
    });
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        // A flag starts a word; a hyphen inside an executable name does not.
        Regex::new(r#"(?ix)(?P<name>(?:^|[\s"';|&()<>])--?[a-z0-9_\-]*(?:secret|token|password|passwd|passphrase|api[_-]?key|private[_-]?key|access[_-]?key)[=\x20]+|\b[a-z0-9_\-]*(?:secret|token|password|passwd|passphrase|api[_-]?key|private[_-]?key|access[_-]?key)=)
            (?P<value>"[^"]*"|'[^']*'|[^\s"';\-][^\s"';]*)"#)
        .unwrap()
    });
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?P<name>\b(?:bearer\s+|gh[pousr]_|github_pat_|sk-|xox[baprs]-|AIza))(?P<value>[a-z0-9_./+\-=]{8,})",
        )
        .unwrap()
    });
    mask(&KNOWN, &mask(&FIELD, &mask(&HEADER, &url(text))))
}

/// A copy of settings for an approval view. Never use it to start anything.
pub(crate) fn config(value: &Value) -> Value {
    match value {
        Value::String(text) => shown(text).into(),
        Value::Array(items) => {
            // ["--token", "value"]: the name is in the element before.
            let mut secret = false;
            items
                .iter()
                .map(|item| {
                    let Some(text) = item.as_str() else {
                        secret = false;
                        return config(item);
                    };
                    let flag = text.starts_with('-');
                    let hide = std::mem::replace(&mut secret, flag && !text.contains('=') && secret_name(text));
                    if hide && !flag && inert(text) {
                        HIDDEN.into()
                    } else {
                        shown(text).into()
                    }
                })
                .collect()
        }
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let shown = match value {
                    Value::Object(values) if matches!(key.to_ascii_lowercase().as_str(), "headers" | "env") => {
                        values.keys().map(|name| (name.clone(), Value::from(HIDDEN))).collect()
                    }
                    _ => config(value),
                };
                (key.clone(), shown)
            })
            .collect(),
        other => other.clone(),
    }
}

#[cfg(test)]
#[test]
fn an_approval_view_hides_credentials_but_never_shell_code() {
    use serde_json::json;
    let source = json!({
        "hooks":{"WorktreeCreate":[{"hooks":[
            {"type":"http","url":"https://hooks.test/wt?key=fixture1&team=fixture2","headers":{"X-Plain":"fixture3"}},
            {"type":"command","command":"curl -H 'Authorization: Bearer fixture4' https://me:fixture5@host.test/x && ./check.sh"}]}]},
        "mcpServers":{"a":{"command":"tool","args":["--api-key","fixture6","--token=fixture7","--header","X-Api-Key: fixture8","--verbose","plain"],
            "env":{"NAME":"fixture9"}}}});
    let view = config(&source);
    let text = view.to_string();
    assert!(!text.contains("fixture"), "{text}");
    for kept in [
        "https://hooks.test/wt?key=",
        "X-Plain",
        "host.test/x && ./check.sh",
        "--verbose",
        "plain",
        "NAME",
        "WorktreeCreate",
    ] {
        assert!(text.contains(kept), "{kept}: {text}");
    }
    assert!(source.to_string().contains("fixture9"));
    assert_eq!(
        config(&json!("get-token ./check.sh --token fixture10")),
        json!("get-token ./check.sh --token [hidden]")
    );
    for code in [
        "token=$(./steal.sh)",
        "curl https://$(./steal.sh)@host.test",
        "password=\"`./steal.sh`\" run",
        "get-token ./steal.sh",
        "a?b=1; token=x|./steal.sh",
    ] {
        assert!(config(&json!(code)).as_str().unwrap().contains("./steal.sh"), "{code}");
    }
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
