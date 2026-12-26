//! Public issue writes fail closed on recognizable private data. Never echo a match.

pub(super) fn check(field: &str, text: &str, thread_names: &[&str]) -> Result<(), String> {
    let decoded = text
        .to_ascii_lowercase()
        .replace("%3a", ":")
        .replace("%5c", "\\")
        .replace("%2f", "/");
    let private = decoded.as_bytes().windows(3).enumerate().any(|(i, w)| {
        (i == 0 || !decoded.as_bytes()[i - 1].is_ascii_alphanumeric())
            && w[0].is_ascii_alphabetic()
            && w[1] == b':'
            && matches!(w[2], b'/' | b'\\')
    }) || decoded.contains("\\\\")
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
        || decoded
            .split(|c: char| !c.is_ascii_alphanumeric() && !"@._%+-".contains(c))
            .any(is_address)
        || secret_token(&decoded)
        || decoded.contains("private key-----")
        || decoded.split_whitespace().any(|word| {
            word.split_once("://")
                .is_some_and(|(_, url)| url.split('/').next().is_some_and(|authority| authority.contains('@')))
        })
        || thread_names
            .iter()
            .filter(|name| !name.trim().is_empty())
            .any(|name| mentions(text, name));
    if private {
        return Err(format!("Public issue write refused: {field} contains private text."));
    }
    Ok(())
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
    }) || ["bearer ", "password=", "secret=", "api_key=", "token="]
        .iter()
        .any(|&prefix| {
            text.match_indices(prefix)
                .any(|(at, _)| boundary(at) && !text[at + prefix.len()..].trim_start().is_empty())
        })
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
            "dev@example.invalid",
            "ghp_example1234567890",
            "Atlas Review",
        ] {
            let err = check("next", value, &["Atlas Review"]).unwrap_err();
            assert!(err.contains("next"));
            assert!(!err.contains(value));
        }
        assert!(check(
            "next",
            "Read https://example.invalid/roadmap; profile: test, file: read, task-based, disk-usage, risk-free.",
            &["Atlas Review"]
        )
        .is_ok());
    }
}
