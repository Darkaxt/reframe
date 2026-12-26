//! Public issue writes fail closed on recognizable private data. Never echo a match.

pub(super) fn check(field: &str, text: &str, thread_names: &[&str]) -> Result<(), String> {
    if is_private(text, thread_names) {
        return Err(format!("Public issue write refused: {field} contains private text."));
    }
    Ok(())
}

fn is_private(text: &str, thread_names: &[&str]) -> bool {
    let (outside, links) = split_web_links(text);
    let outside = decode(&outside);
    let lower = outside.to_ascii_lowercase();
    links.iter().any(|link| private_link(link, thread_names))
        || has_local_path(&lower)
        || has_address(&lower)
        || secret_token(&lower)
        || secret_assignment(&outside)
        || auth_header(&outside)
        || lower.contains("private key-----")
        || thread_names
            .iter()
            .filter(|name| !name.trim().is_empty())
            .any(|name| mentions(text, name) || mentions(&outside, name))
}

/// `%2F` and the like as the characters they stand for (printable ASCII only).
fn decode(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        output.push_str(&rest[..at]);
        let code = rest
            .get(at + 1..at + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = code.filter(|byte| (b' '..=b'~').contains(byte)) {
            output.push(byte as char);
            rest = &rest[at + 3..];
        } else {
            output.push('%');
            rest = &rest[at + 1..];
        }
    }
    output.push_str(rest);
    output
}

fn has_address(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !"@._%+-".contains(c))
        .any(is_address)
}

fn split_web_links(text: &str) -> (String, Vec<&str>) {
    let lower = text.to_ascii_lowercase();
    let mut outside = String::with_capacity(text.len());
    let mut links = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &lower[cursor..];
        let next = rest.find("https://").into_iter().chain(rest.find("http://")).min();
        let Some(rel) = next else {
            outside.push_str(&text[cursor..]);
            break;
        };
        let start = cursor + rel;
        outside.push_str(&text[cursor..start]);
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .map_or(text.len(), |len| start + len);
        let link = text[start..end].trim_end_matches([',', ';', '.']);
        links.push(link);
        outside.push(' ');
        cursor = start + link.len();
    }
    (outside, links)
}

fn private_link(link: &str, thread_names: &[&str]) -> bool {
    let Some((_, rest)) = link.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if decode(authority).contains('@') || secret_token(&decode(link).to_ascii_lowercase()) {
        return true;
    }
    // The route is public; what is handed to it is checked like any other text, once it is
    // split where the link itself splits it and decoded. It may be a link again.
    rest.split(['?', '#', '&']).skip(1).any(|part| {
        let (key, value) = part.split_once('=').unwrap_or(("", part));
        let (key, value) = (decode(&key.replace('+', " ")), decode(&value.replace('+', " ")));
        (!value.trim().is_empty() && is_secret_key(&key.to_ascii_lowercase()))
            || is_private(&key, thread_names)
            || is_private(&value, thread_names)
    })
}

fn has_local_path(decoded: &str) -> bool {
    let bytes = decoded.as_bytes();
    let windows_drive = bytes.windows(3).enumerate().any(|(i, w)| {
        (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && w[0].is_ascii_alphabetic()
            && w[1] == b':'
            && matches!(w[2], b'/' | b'\\')
    });
    let git_bash_drive = bytes.windows(3).enumerate().any(|(i, w)| {
        (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && !matches!(bytes[i - 1], b'/' | b'.')))
            && w[0] == b'/'
            && w[1].is_ascii_alphabetic()
            && w[2] == b'/'
    });
    let env_home = decoded.contains("%userprofile%")
        || decoded.contains("$env:")
        || decoded.match_indices("$home").any(|(at, _)| {
            !decoded[at + "$home".len()..]
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    windows_drive
        || git_bash_drive
        || env_home
        || decoded.contains("\\\\")
        || [
            "file://",
            "/users/",
            "/home/",
            "/root/",
            "/tmp/",
            "/private/",
            "/mnt/",
            "~/",
        ]
        .iter()
        .any(|p| decoded.contains(p))
}

fn is_address(word: &str) -> bool {
    let Some((user, domain)) = word.split_once('@') else {
        return false;
    };
    !user.is_empty()
        && domain.trim_matches('.').rsplit_once('.').is_some_and(|(host, tld)| {
            !host.is_empty() && tld.bytes().all(|c| c.is_ascii_alphabetic()) && tld.len() >= 2
        })
}

fn is_secret_key(key: &str) -> bool {
    const NAMES: [&str; 12] = [
        "password",
        "passwd",
        "pwd",
        "secret",
        "api_key",
        "apikey",
        "token",
        "access_key",
        "private_key",
        "client_secret",
        "signature",
        "sig",
    ];
    NAMES.iter().any(|&name| {
        key == name
            || key
                .strip_suffix(name)
                .is_some_and(|prefix| prefix.ends_with('_') || prefix.ends_with('-'))
    })
}

fn secret_token(text: &str) -> bool {
    let boundary = |at: usize| {
        !text[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    };
    let count = |rest: &str| {
        rest.bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'-'))
            .count()
    };
    [
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "sk-",
        "akia",
        "asia",
        "xoxb-",
        "xoxp-",
    ]
    .iter()
    .any(|&prefix| {
        text.match_indices(prefix)
            .any(|(at, _)| boundary(at) && count(&text[at + prefix.len()..]) >= 12)
    })
}

fn secret_assignment(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
        if !is_ident(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_ident(bytes[i]) {
            i += 1;
        }
        let key = &text[start..i];
        if !is_secret_key(&key.to_ascii_lowercase()) {
            continue;
        }
        let quoted_key = start > 0 && matches!(bytes[start - 1], b'"' | b'\'');
        let mut rest = &text[i..];
        if quoted_key {
            let Some(after_quote) = rest.strip_prefix(bytes[start - 1] as char) else {
                continue;
            };
            rest = after_quote;
        }
        rest = rest.trim_start_matches([' ', '\t']);
        // "token: ..." is prose too: without quotes a colon counts only before an opaque value.
        let colon = rest.starts_with(':');
        let Some(after_sep) = rest.strip_prefix(['=', ':']) else {
            continue;
        };
        let value = after_sep.trim_start_matches([' ', '\t']);
        let value = if let Some(inner) = value.strip_prefix('"') {
            inner.split('"').next().unwrap_or_default()
        } else if let Some(inner) = value.strip_prefix('\'') {
            inner.split('\'').next().unwrap_or_default()
        } else {
            value.split_whitespace().next().unwrap_or_default()
        };
        let value = value.trim_end_matches([',', ';', '.', ')']);
        if !value.trim().is_empty() && (!colon || quoted_key || is_opaque_credential(value)) {
            return true;
        }
    }
    false
}

fn auth_header(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for scheme in ["bearer", "basic"] {
        for (at, _) in lower.match_indices(scheme) {
            if at > 0
                && text[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                continue;
            }
            if scheme == "basic" && !lower[..at].contains("authorization") {
                continue;
            }
            let after = &text[at + scheme.len()..];
            if !after.starts_with([' ', '\t']) {
                continue;
            }
            let token = after
                .trim_start_matches([' ', '\t'])
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_matches(['"', '\'', ',', ';', ')', ']', '.']);
            if is_opaque_credential(token) {
                return true;
            }
        }
    }
    false
}

fn is_opaque_credential(token: &str) -> bool {
    if token.len() < 8
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'='))
    {
        return false;
    }
    token.bytes().any(|b| b.is_ascii_digit() || b == b'=') || token.bytes().skip(1).any(|b| b.is_ascii_uppercase())
}

pub(super) fn mentions(text: &str, name: &str) -> bool {
    let text = text.to_lowercase();
    text.match_indices(&name.to_lowercase()).any(|(start, hit)| {
        !text[..start].chars().next_back().is_some_and(char::is_alphanumeric)
            && !text[start + hit.len()..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_paths_addresses_secrets_and_thread_names_without_echoing_them() {
        for value in [
            r"C:\Example\repo",
            "/home/example/repo",
            "/c/Users/example/repo",
            "%USERPROFILE%\\file",
            "$HOME/file",
            "$env:TEMP",
            "dev@example.invalid",
            "ghp_example1234567890",
            "password = supersecret",
            r#"{"api_key": "abc12345"}"#,
            "X_TOKEN = tok12345",
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def",
            "Authorization: Basic dXNlcjpwYXNz",
            "https://user:pass@example.invalid/repo",
            "https://example.invalid/api?token=abc12345",
            "https://example.invalid/callback#access_token=abc12345",
            "api_key: abc12345, then retry",
            "token: AbcDefGhijk",
            "https://example.invalid/open?path=%2Fhome%2Fexample%2Fnotes",
            "https://example.invalid/open?to=dev%40example.invalid",
            "https://example.invalid/open?Api%5FKey=abc12345",
            "https://example.invalid/login?next=%2Fdone%3Faccess_token%3Dabc12345",
            "https://example.invalid/login?next=https%3A%2F%2Fexample.invalid%2Fdone%3Ftoken%3Dabc12345",
            "https://example.invalid/search?q=Atlas%20Review",
            "https://example.invalid/search?q=Atlas+Review",
            "https://example.invalid/notes#Atlas%20Review",
            "Atlas Review",
        ] {
            let err = check("next", value, &["Atlas Review"]).unwrap_err();
            assert!(err.contains("next"), "missing field for {value}");
            assert!(!err.contains(value), "echoed value for {value}");
        }
        for safe in [
            "Read https://example.invalid/roadmap; profile: test, file: read, task-based, disk-usage, risk-free.",
            "See https://api.github.com/users/example for details.",
            "See https://example.invalid/home/start?tab=stages#criteria, 100% done.",
            "See https://example.invalid/login?next=https%3A%2F%2Fexample.invalid%2Fhome%2Fstart%3Ftab%3Dstages.",
            "See https://github.com/example/roadmap/issues?q=is%3Aopen+label%3Astage for the list.",
            "Document bearer authentication and basic auth flow.",
            "Note that the token expires after one hour.",
            "Check basic read/write access and the bearer file.rs; token: required, signature: unchanged.",
        ] {
            assert!(
                check("next", safe, &["Atlas Review"]).is_ok(),
                "rejected safe text: {safe}"
            );
        }
    }
}
