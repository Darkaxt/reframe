//! GitHub is authoritative; snapshots are only for recall and queued writes.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::cli_request::{self, Error};

pub(super) trait Gh {
    fn request(&self, args: &[&str], checkout: Option<&Path>, input: Option<&Value>) -> Result<Value, Error>;

    fn json(&self, args: &[&str], checkout: Option<&Path>) -> Result<Value, Error> {
        self.request(args, checkout, None)
    }

    fn body(&self, method: &str, endpoint: &str, body: &str) -> Result<Value, Error> {
        self.request(
            &["api", "-X", method, endpoint, "--input", "-"],
            None,
            Some(&serde_json::json!({"body": body})),
        )
    }
}

pub(super) struct Cli;
impl Gh for Cli {
    fn request(&self, args: &[&str], checkout: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
        cli(args, checkout, input, Duration::from_secs(12))
    }
}

pub(super) fn cli(
    args: &[&str],
    checkout: Option<&Path>,
    input: Option<&Value>,
    timeout: Duration,
) -> Result<Value, Error> {
    let input = input.map(|value| value.to_string().into_bytes());
    let bytes = cli_request::run("gh", args, checkout, timeout, input)?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Refused("GitHub CLI returned invalid JSON".into()))
}

#[derive(Clone, Debug)]
pub(super) struct Issue<'a> {
    pub repo: &'a str,
    pub owner: &'a str,
    pub name: &'a str,
    pub number: &'a str,
}

const GONE: &str = "Stage issue no longer exists or is inaccessible.";
const MOVED: &str = "Stage issue moved or no longer identifies a GitHub issue; give the new issue reference";
const RESTORE_CONFLICT: &str =
    "Another edit landed while restoring an overwritten outside edit; inspect its edit history";

/// The named issue is gone for good, unlike a refusal such as an expired login.
pub(super) fn is_gone(error: &Error) -> bool {
    matches!(error, Error::Refused(text) if text == GONE || text == MOVED)
}

impl<'a> Issue<'a> {
    pub fn parse(reference: &'a str) -> Option<Self> {
        let (repo, number) = reference.split_once('#')?;
        let (owner, name) = repo.split_once('/')?;
        let good = |part: &str| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if !good(owner)
            || !good(name)
            || !number.bytes().all(|b| b.is_ascii_digit())
            || number.parse::<u64>().ok()? == 0
        {
            return None;
        }
        Some(Self {
            repo,
            owner,
            name,
            number,
        })
    }

    pub fn endpoint(&self) -> String {
        format!("repos/{}/issues/{}", self.repo, self.number)
    }

    pub fn read(&self, gh: &impl Gh) -> Result<Value, Error> {
        let metadata = match gh.json(&["api", &self.endpoint()], None) {
            Err(Error::Refused(text)) if text.contains("HTTP 404") || text.contains("HTTP 410") => {
                return Err(Error::Refused(GONE.into()));
            }
            other => other?,
        };
        self.verify_identity(&metadata)?;
        Ok(metadata)
    }

    pub fn verify_identity(&self, metadata: &Value) -> Result<(), Error> {
        let expected = format!("https://github.com/{}/issues/{}", self.repo, self.number);
        if metadata["pull_request"].is_object()
            || !metadata["html_url"]
                .as_str()
                .is_some_and(|url| url.eq_ignore_ascii_case(&expected))
        {
            return Err(Error::Refused(MOVED.into()));
        }
        Ok(())
    }

    pub fn has_write_access(
        &self,
        gh: &impl Gh,
        login: &str,
        association: Option<&str>,
        cache: &mut HashMap<String, bool>,
    ) -> Result<bool, Error> {
        if association == Some("OWNER") || login.eq_ignore_ascii_case(self.owner) {
            return Ok(true);
        }
        if login.is_empty()
            || !login
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'[' | b']'))
        {
            return Ok(false);
        }
        let key = login.to_ascii_lowercase();
        if let Some(&allowed) = cache.get(&key) {
            return Ok(allowed);
        }
        let endpoint = format!("repos/{}/collaborators/{login}/permission", self.repo);
        let allowed = match gh.json(&["api", &endpoint], None) {
            Ok(reply) => matches!(reply["permission"].as_str(), Some("admin" | "write")),
            Err(Error::Offline) => return Err(Error::Offline),
            Err(Error::Refused(_)) => false,
        };
        cache.insert(key, allowed);
        Ok(allowed)
    }

    pub fn public(&self, gh: &impl Gh) -> Result<bool, Error> {
        let repo = gh.json(&["api", &format!("repos/{}", self.repo)], None)?;
        match repo["visibility"].as_str() {
            Some("private" | "internal") => Ok(false),
            Some("public") => Ok(true),
            _ => Err(Error::Refused("Repository visibility could not be verified".into())),
        }
    }

    pub fn comments(&self, gh: &impl Gh) -> Result<Vec<Value>, Error> {
        let reply = gh.json(
            &[
                "api",
                "--paginate",
                "--slurp",
                &format!("{}/comments?per_page=100", self.endpoint()),
            ],
            None,
        )?;
        reply
            .as_array()
            .map(|pages| pages.iter().filter_map(Value::as_array).flatten().cloned().collect())
            .ok_or_else(|| Error::Refused("GitHub returned no comment list".into()))
    }

    fn revisions(&self, gh: &impl Gh) -> Result<Vec<String>, Error> {
        const QUERY: &str = "query($owner:String!,$repo:String!,$id:Int!) { repository(owner:$owner,name:$repo) { issue(number:$id) { userContentEdits(first:12) { nodes { diff } } } } }";
        let reply = gh.json(
            &[
                "api",
                "graphql",
                "-f",
                &format!("query={QUERY}"),
                "-f",
                &format!("owner={}", self.owner),
                "-f",
                &format!("repo={}", self.name),
                "-F",
                &format!("id={}", self.number),
            ],
            None,
        )?;
        reply["data"]["repository"]["issue"]["userContentEdits"]["nodes"]
            .as_array()
            .and_then(|nodes| nodes.iter().map(|node| node["diff"].as_str().map(normalize)).collect())
            .ok_or_else(|| Error::Refused("GitHub issue edit history could not be read".into()))
    }

    /// Whether this update's own write is in `current` and replaced an edit it had not seen.
    pub fn overwrote(&self, gh: &impl Gh, current: &str, receipt: &str) -> Result<bool, Error> {
        match receipt_digest(current, &update_prefix(receipt)) {
            Some(expected) => Ok(self.replaced(gh, receipt, expected)?.is_some()),
            None => Ok(false),
        }
    }

    /// The outside edit that the write marked with `expected` replaced, and whether nothing came after it.
    fn replaced(&self, gh: &impl Gh, receipt: &str, expected: &str) -> Result<Option<(String, bool)>, Error> {
        let revisions = self.revisions(gh)?;
        let marker = format!("{}{expected} -->", update_prefix(receipt));
        let written = revisions.iter().rposition(|revision| revision.contains(&marker));
        let Some(previous) = written.and_then(|index| revisions.get(index + 1)) else {
            return Err(Error::Refused(
                "Cannot verify the predecessor of the queued issue edit".into(),
            ));
        };
        Ok((digest(previous) != expected).then(|| (previous.to_owned(), written == Some(0))))
    }

    /// Puts back the outside edit that our `written` body replaced.
    fn restore(&self, gh: &impl Gh, written: &str, overwritten: &str, landed: &Cell<bool>) -> Result<(), Error> {
        gh.body("PATCH", &self.endpoint(), overwritten)?;
        landed.set(false);
        let revisions = self.revisions(gh)?;
        if predecessor(&revisions, overwritten) == Some(normalize(written).as_str()) {
            return Ok(());
        }
        Err(Error::Refused(RESTORE_CONFLICT.into()))
    }

    /// The body with the edit. `landed` says, for a refusal too, whether the edit is on GitHub.
    pub fn write_body(
        &self,
        gh: &impl Gh,
        receipt: &str,
        landed: &Cell<bool>,
        edit: impl Fn(&str, &str) -> Result<String, Error>,
    ) -> Result<String, Error> {
        let prefix = update_prefix(receipt);
        let mut restore: Option<(String, String)> = None;
        for _ in 0..3 {
            let current = self.read(gh)?;
            if current["state"] != "open" {
                return Err(Error::Refused("Issue closed while updating".into()));
            }
            let current = current["body"].as_str().unwrap_or_default();
            let preimage = digest(current);
            let (base, to_restore) = match restore.take() {
                Some((previous, overwritten)) => {
                    if normalize(current) == previous {
                        (overwritten.clone(), Some(overwritten))
                    } else {
                        return Err(Error::Refused(RESTORE_CONFLICT.into()));
                    }
                }
                None => {
                    if let Some(expected) = receipt_digest(current, &prefix) {
                        // The previous process might have lost the response after GitHub applied its PATCH.
                        landed.set(true);
                        let Some((previous, latest)) = self.replaced(gh, receipt, expected)? else {
                            return Ok(current.into());
                        };
                        if !latest {
                            return Err(Error::Refused(
                                "The issue was edited after this update overwrote another edit; inspect its edit history"
                                    .into(),
                            ));
                        }
                        (previous.clone(), Some(previous))
                    } else {
                        (current.to_owned(), None)
                    }
                }
            };
            let marker = format!("{prefix}{preimage} -->");
            let body = match edit(&base, &marker) {
                Ok(body) => body,
                Err(err) => {
                    if let Some(overwritten) = to_restore {
                        return Err(match (err, self.restore(gh, current, &overwritten, landed)) {
                            (err, Ok(())) => err,
                            (Error::Refused(first), Err(Error::Refused(then))) => {
                                Error::Refused(format!("{}. {then}", first.trim_end_matches('.')))
                            }
                            _ => Error::Offline,
                        });
                    }
                    return Err(err);
                }
            };
            if normalize(&body) == normalize(current) {
                return Ok(body);
            }
            gh.body("PATCH", &self.endpoint(), &body)?;
            landed.set(true);
            let revisions = self.revisions(gh)?;
            let Some(previous) = predecessor(&revisions, &body) else {
                return Err(Error::Refused(
                    "Body was written but its predecessor could not be verified".into(),
                ));
            };
            if previous == normalize(current) {
                return Ok(body);
            }
            restore = Some((normalize(&body), previous.to_owned()));
        }
        if let Some((written, overwritten)) = restore {
            if let Ok(current) = self.read(gh) {
                if normalize(current["body"].as_str().unwrap_or_default()) == written {
                    let _ = self.restore(gh, &written, &overwritten, landed);
                }
            }
        }
        Err(Error::Refused(
            "Issue body changed concurrently through three attempts; inspect its edit history before retrying".into(),
        ))
    }
}

fn update_prefix(receipt: &str) -> String {
    format!("<!-- reframe-stage:{receipt}:update:")
}

fn receipt_digest<'a>(body: &'a str, prefix: &str) -> Option<&'a str> {
    let (_, suffix) = body.split_once(prefix)?;
    suffix.split_once(" -->").map(|(digest, _)| digest)
}

fn predecessor<'a>(revisions: &'a [String], written: &str) -> Option<&'a str> {
    let written = normalize(written);
    let index = revisions.iter().position(|revision| *revision == written)?;
    revisions.get(index + 1).map(String::as_str)
}

fn digest(text: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(normalize(text).as_bytes()))
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n")
}
