//! Plugin `engines.claude-code` semver range acceptance for a stable client.
//! Source: https://github.com/Twigpine/openclaude/tree/2fb88b8f9820f2cb2a3fc3389091feb118ca4e78/src
//! Ported from `utils/plugins/pluginLoader.ts` (`pluginEnginesIncompatibility`)
//! and `utils/plugins/pluginEngines.test.ts`.

use serde_json::Value;
use std::cmp::Ordering;

type Semver = (u64, u64, u64);

pub(super) fn check(manifest: &Value) -> Result<(), String> {
    check_version(manifest, crate::CLAUDE_COMPAT_VERSION)
}

pub(super) fn valid_npm_version_spec(spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains(['?', '#', '/', '\\'])
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control())
    {
        return false;
    }
    super::token(trimmed) || parse_range(trimmed).is_some()
}

pub(super) fn select_npm_version<'a>(
    spec: &str,
    versions: impl IntoIterator<Item = &'a str>,
    dist_tags: Option<&serde_json::Map<String, Value>>,
) -> Option<&'a str> {
    let trimmed = spec.trim();
    let all: Vec<&'a str> = versions.into_iter().collect();
    if let Some(tag_ver) = dist_tags.and_then(|m| m.get(trimmed)).and_then(Value::as_str) {
        if let Some(&found) = all.iter().find(|&&v| v == tag_ver) {
            return Some(found);
        }
    }
    if let Some(&exact) = all.iter().find(|&&v| v == trimmed) {
        return Some(exact);
    }
    let alternatives = parse_range(trimmed)?;
    all.into_iter()
        .filter_map(|v| {
            let parsed = parse_stable_version(v)?;
            alternatives
                .iter()
                .any(|set| set.iter().all(|c| c.matches(parsed)))
                .then_some((parsed, v))
        })
        .max_by_key(|(parsed, _)| *parsed)
        .map(|(_, v)| v)
}

fn check_version(manifest: &Value, client_version: &str) -> Result<(), String> {
    let Some(engines_val) = manifest.get("engines") else {
        return Ok(());
    };
    if engines_val.is_null() {
        return Ok(());
    }
    let Some(engines) = engines_val.as_object() else {
        return Err("Plugin declares a malformed engines field".into());
    };
    if engines.values().any(|v| !v.is_string()) {
        return Err("Plugin declares a malformed engines field".into());
    }
    let Some(raw_range) = engines.get("claude-code").and_then(Value::as_str) else {
        return Ok(());
    };
    let range = raw_range.trim();
    if range == "*" || range.eq_ignore_ascii_case("x") {
        return Ok(());
    }
    let client =
        parse_stable_version(client_version).ok_or_else(|| "Invalid running claude-code version".to_string())?;
    let alternatives =
        parse_range(range).ok_or_else(|| "Plugin declares an invalid claude-code engine range".to_string())?;
    if alternatives.iter().any(|set| set.iter().all(|c| c.matches(client))) {
        Ok(())
    } else {
        Err(format!(
            "Plugin requires a different claude-code engine range than running version {client_version}"
        ))
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Eq,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Clone, Copy, Debug)]
struct Bound {
    ver: Semver,
    pre: bool,
}

impl Bound {
    fn stable(ver: Semver) -> Self {
        Self { ver, pre: false }
    }

    fn pre(ver: Semver) -> Self {
        Self { ver, pre: true }
    }

    fn cmp_client(self, client: Semver) -> Ordering {
        match client.cmp(&self.ver) {
            Ordering::Equal if self.pre => Ordering::Greater,
            ord => ord,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Comparator {
    op: Op,
    bound: Bound,
}

impl Comparator {
    fn matches(self, client: Semver) -> bool {
        let ord = self.bound.cmp_client(client);
        match self.op {
            Op::Eq => ord == Ordering::Equal,
            Op::Gt => ord == Ordering::Greater,
            Op::Gte => ord != Ordering::Less,
            Op::Lt => ord == Ordering::Less,
            Op::Lte => ord != Ordering::Greater,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: bool,
}

impl Partial {
    fn is_complete(self) -> bool {
        self.major.is_some() && self.minor.is_some() && self.patch.is_some()
    }

    fn floor(self) -> Bound {
        Bound {
            ver: (
                self.major.unwrap_or(0),
                self.minor.unwrap_or(0),
                self.patch.unwrap_or(0),
            ),
            pre: self.pre,
        }
    }

    fn next_partial(self) -> Option<Semver> {
        match (self.major, self.minor, self.patch) {
            (Some(maj), None, _) => Some((maj.checked_add(1)?, 0, 0)),
            (Some(maj), Some(min), None) => Some((maj, min.checked_add(1)?, 0)),
            _ => None,
        }
    }
}

fn parse_range(input: &str) -> Option<Vec<Vec<Comparator>>> {
    let mut alternatives = Vec::new();
    for raw_alt in input.split("||") {
        let alt = raw_alt.trim();
        if alt.is_empty() {
            return None;
        }
        alternatives.push(parse_alternative(alt)?);
    }
    (!alternatives.is_empty()).then_some(alternatives)
}

fn parse_alternative(alt: &str) -> Option<Vec<Comparator>> {
    if alt.contains(" - ") {
        let mut parts = alt.split(" - ");
        let left = parts.next()?.trim();
        let right = parts.next()?.trim();
        if parts.next().is_some() || left.split_whitespace().count() != 1 || right.split_whitespace().count() != 1 {
            return None;
        }
        return parse_hyphen(left, right);
    }

    let tokens: Vec<&str> = alt.split_whitespace().collect();
    let mut comparators = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let (op_str, rest) = split_operator(tokens[i]);
        let ver_str = if rest.is_empty() {
            if op_str.is_empty() {
                return None;
            }
            i += 1;
            *tokens.get(i)?
        } else {
            rest
        };
        if ver_str.starts_with(['<', '>', '=', '~', '^']) {
            return None;
        }
        expand_comparator(op_str, ver_str, &mut comparators)?;
        i += 1;
    }
    (!comparators.is_empty()).then_some(comparators)
}

fn split_operator(token: &str) -> (&str, &str) {
    for prefix in ["~>", ">=", "<=", ">", "<", "=", "^", "~"] {
        if let Some(rest) = token.strip_prefix(prefix) {
            return (prefix, rest);
        }
    }
    ("", token)
}

fn parse_hyphen(left: &str, right: &str) -> Option<Vec<Comparator>> {
    let lo = parse_partial(left)?;
    let hi = parse_partial(right)?;
    let mut out = vec![Comparator {
        op: Op::Gte,
        bound: lo.floor(),
    }];
    if hi.is_complete() {
        out.push(Comparator {
            op: Op::Lte,
            bound: hi.floor(),
        });
    } else if let Some(upper) = hi.next_partial() {
        out.push(Comparator {
            op: Op::Lt,
            bound: Bound::pre(upper),
        });
    }
    Some(out)
}

fn expand_comparator(op: &str, ver_str: &str, out: &mut Vec<Comparator>) -> Option<()> {
    let p = parse_partial(ver_str)?;
    let any = Comparator {
        op: Op::Gte,
        bound: Bound::stable((0, 0, 0)),
    };
    let none = Comparator {
        op: Op::Lt,
        bound: Bound::pre((0, 0, 0)),
    };
    match op {
        "" | "=" => {
            if p.is_complete() {
                out.push(Comparator {
                    op: Op::Eq,
                    bound: p.floor(),
                });
            } else if let Some(upper) = p.next_partial() {
                out.push(Comparator {
                    op: Op::Gte,
                    bound: p.floor(),
                });
                out.push(Comparator {
                    op: Op::Lt,
                    bound: Bound::pre(upper),
                });
            } else {
                out.push(any);
            }
        }
        ">" => {
            if p.is_complete() {
                out.push(Comparator {
                    op: Op::Gt,
                    bound: p.floor(),
                });
            } else if let Some(next) = p.next_partial() {
                out.push(Comparator {
                    op: Op::Gte,
                    bound: Bound::stable(next),
                });
            } else {
                out.push(none);
            }
        }
        ">=" => out.push(Comparator {
            op: Op::Gte,
            bound: p.floor(),
        }),
        "<" => {
            if p.is_complete() {
                out.push(Comparator {
                    op: Op::Lt,
                    bound: p.floor(),
                });
            } else if p.major.is_some() {
                out.push(Comparator {
                    op: Op::Lt,
                    bound: Bound::pre(p.floor().ver),
                });
            } else {
                out.push(none);
            }
        }
        "<=" => {
            if p.is_complete() {
                out.push(Comparator {
                    op: Op::Lte,
                    bound: p.floor(),
                });
            } else if let Some(upper) = p.next_partial() {
                out.push(Comparator {
                    op: Op::Lt,
                    bound: Bound::pre(upper),
                });
            } else {
                out.push(any);
            }
        }
        "~" | "~>" => {
            if let Some(maj) = p.major {
                let upper = match p.minor {
                    None => (maj.checked_add(1)?, 0, 0),
                    Some(min) => (maj, min.checked_add(1)?, 0),
                };
                out.push(Comparator {
                    op: Op::Gte,
                    bound: p.floor(),
                });
                out.push(Comparator {
                    op: Op::Lt,
                    bound: Bound::pre(upper),
                });
            } else {
                out.push(any);
            }
        }
        "^" => {
            if let Some(maj) = p.major {
                let upper = match (maj, p.minor, p.patch) {
                    (m, None, _) => (m.checked_add(1)?, 0, 0),
                    (m, Some(_), _) if m > 0 => (m.checked_add(1)?, 0, 0),
                    (0, Some(min), None) => (0, min.checked_add(1)?, 0),
                    (0, Some(min), _) if min > 0 => (0, min.checked_add(1)?, 0),
                    (0, Some(0), Some(pat)) => (0, 0, pat.checked_add(1)?),
                    _ => unreachable!(),
                };
                out.push(Comparator {
                    op: Op::Gte,
                    bound: p.floor(),
                });
                out.push(Comparator {
                    op: Op::Lt,
                    bound: Bound::pre(upper),
                });
            } else {
                out.push(any);
            }
        }
        _ => return None,
    }
    Some(())
}

fn parse_stable_version(raw: &str) -> Option<Semver> {
    let p = parse_partial(raw)?;
    if p.pre {
        return None;
    }
    Some((p.major?, p.minor?, p.patch?))
}

fn parse_partial(raw: &str) -> Option<Partial> {
    let s = raw.strip_prefix('v').unwrap_or(raw);
    if s.is_empty() {
        return None;
    }
    let (without_build, has_build) = match s.split_once('+') {
        Some((before, build)) if valid_build(build) => (before, true),
        Some(_) => return None,
        None => (s, false),
    };
    let (core, pre) = match without_build.split_once('-') {
        Some((before, pre_str)) if valid_prerelease(pre_str) => (before, true),
        Some(_) => return None,
        None => (without_build, false),
    };

    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let major = parse_component(parts[0])?;
    let minor = match parts.get(1) {
        Some(part) => {
            let v = parse_component(part)?;
            if major.is_none() && v.is_some() {
                return None;
            }
            v
        }
        None => None,
    };
    let patch = match parts.get(2) {
        Some(part) => {
            let v = parse_component(part)?;
            if (major.is_none() || minor.is_none()) && v.is_some() {
                return None;
            }
            v
        }
        None => None,
    };
    if (pre || has_build) && (major.is_none() || minor.is_none() || patch.is_none()) {
        return None;
    }
    Some(Partial {
        major,
        minor,
        patch,
        pre,
    })
}

fn parse_component(s: &str) -> Option<Option<u64>> {
    if s == "*" || s.eq_ignore_ascii_case("x") {
        return Some(None);
    }
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    Some(Some(s.parse().ok()?))
}

fn valid_prerelease(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|id| {
            !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !(id.bytes().all(|b| b.is_ascii_digit()) && id.len() > 1 && id.starts_with('0'))
        })
}

fn valid_build(s: &str) -> bool {
    !s.is_empty()
        && s.split('.')
            .all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(range: &str) -> Value {
        json!({
            "name": "test-plugin",
            "engines": { "claude-code": range }
        })
    }

    #[test]
    fn missing_or_unknown_engines_are_compatible() {
        assert!(check(&json!({ "name": "test-plugin" })).is_ok());
        assert!(check(&json!({ "name": "test-plugin", "engines": null })).is_ok());
        assert!(check(&json!({ "name": "test-plugin", "engines": { "other-host": ">=99.0.0" } })).is_ok());
    }

    #[test]
    fn malformed_engines_field_is_rejected() {
        assert!(check(&json!({ "name": "p", "engines": ">=1.0.0" })).is_err());
        assert!(check(&json!({ "name": "p", "engines": { "claude-code": 123 } })).is_err());
        assert!(check(&json!({ "name": "p", "engines": { "other": true } })).is_err());
    }

    #[test]
    fn compat_version_matches_expected_ranges() {
        for range in [
            "*",
            "x",
            "X",
            "2.x",
            "2.1.x",
            "2.*",
            "2.1.*",
            ">=2.0.0",
            "^2.1.0",
            "~2.1.300",
            "~>2.1.300",
            "~> 2.1.300",
            "2.0.0 - 2.2.0",
            ">=99.0.0 || >=2.1.336",
            "v2.1.336",
            "=v2.1.336",
            ">= 2.1.336",
            "^ 2.1.0",
            "~ 2.1.0",
            ">=2.1.0+build.1",
            "2.0.0+a - 2.2.0+b",
            ">=2.1.336-rc.1",
        ] {
            assert!(check(&manifest(range)).is_ok(), "expected compatible: {range}");
        }
    }

    #[test]
    fn incompatible_ranges_fail_without_echoing_untrusted_range() {
        let untrusted = ">=99.0.0-secret.range";
        let err = check(&manifest(untrusted)).unwrap_err();
        assert!(err.contains(crate::CLAUDE_COMPAT_VERSION));
        assert!(!err.contains("invalid"));
        assert!(!err.contains(untrusted));
    }

    #[test]
    fn invalid_ranges_fail_without_echoing_untrusted_range() {
        for range in [
            "not-a-range",
            ">=2.0.0 definitely-invalid",
            ">=2.0.0 ||",
            "||",
            "1.2.3.4",
            ">=",
            " ",
            "2.1-rc.1",
            "2.1.0-01",
            "02.1.x",
            "2.1-rc.1 || >=2.0.0",
            "+build",
            ">=99.0.0 || +build",
            ">=2.0.0 +build",
            ">=2.0.0+build+extra",
            ">>99.0.0",
            "=>99.0.0",
            "~^1.0.0",
            "0.x.99",
            "1.x.5",
            "x.1",
        ] {
            let err = check(&manifest(range)).unwrap_err();
            assert!(err.contains("invalid"), "expected invalid for {range}: {err}");
            assert!(
                !err.contains(range.trim()) || range.trim().is_empty(),
                "must not echo range: {range}"
            );
        }
    }

    #[test]
    fn upstream_0_36_0_cases_match() {
        let v = "0.36.0";
        for range in [
            "x.x",
            "x.x.x",
            "0.x",
            "0.36.x",
            "0.*",
            "^0.36.0",
            "~0.36.0",
            "~>0.36.0",
            ">=0.30.0 <1.0.0",
            "0.30.0 - 0.40.0",
            ">=99.0.0 || >=0.30.0",
            ">= 0.30.0",
            "^ 0.36.0",
            "~ 0.36.0",
            ">=0.30.0+build",
            "0.30.0+build - 0.40.0+build",
            "v0.36.0",
            "=v0.36.0",
            ">=v0.30.0",
            "=0.36.0",
        ] {
            assert!(check_version(&manifest(range), v).is_ok(), "expected ok: {range}");
        }
        assert!(check_version(&manifest("^ 1.0.0"), v).unwrap_err().contains(v));
        assert!(check_version(&manifest(">=99.0.0+build"), v).unwrap_err().contains(v));
        assert!(check_version(&manifest(">=0.36.0"), "0.36.0-rc.1").is_err());
    }
}
