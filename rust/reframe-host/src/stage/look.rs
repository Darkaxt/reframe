//! What another part of the host asks about an issue or a folder, without a stage of its own (delivery.rs).

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::body;
use super::facts;
use super::github::{cli, Gh, Issue};
use crate::cli_request::Error;

/// An issue as a delivery needs it: whether it is closed, and its unticked criteria.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Look {
    pub closed: bool,
    pub left: Vec<String>,
}

/// gh, which has to answer within the time.
struct Within(Duration);

impl Gh for Within {
    fn request(&self, args: &[&str], checkout: Option<&Path>, input: Option<&Value>) -> Result<Value, Error> {
        cli(args, checkout, input, self.0)
    }
}

/// Reads the issue `owner/repo#number`; an error says why it could not be read.
pub(crate) fn look(reference: &str) -> Result<Look, String> {
    look_with(reference, &Within(Duration::from_secs(5)))
}

pub(super) fn look_with(reference: &str, gh: &impl Gh) -> Result<Look, String> {
    let issue = Issue::parse(reference).ok_or("it is not an issue")?;
    let metadata = issue.read(gh).map_err(|error| match error {
        Error::Offline => "GitHub did not answer".to_owned(),
        Error::Refused(text) => text.trim_end_matches('.').to_owned(),
    })?;
    let text = metadata["body"].as_str().unwrap_or_default();
    Ok(Look {
        closed: metadata["state"] == "closed",
        left: body::criteria(text)
            .filter(|(_, _, open)| *open)
            .map(|(_, caption, _)| caption.trim().to_owned())
            .collect(),
    })
}

/// `owner/repo#number`, when the text is an issue's name.
pub(crate) fn issue_name(text: &str) -> Option<String> {
    let issue = Issue::parse(text)?;
    Some(format!("{}#{}", issue.repo, issue.number.parse::<u64>().ok()?))
}

/// The GitHub repository (`owner/repo`) a folder is a checkout of.
pub(crate) fn repository(folder: &Path) -> Option<String> {
    facts::origin(folder)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{FakeGh, ISSUE};
    use super::*;

    #[test]
    fn reads_whether_an_issue_is_closed_and_what_is_left() {
        let gh = FakeGh::default();
        let look = look_with(ISSUE, &gh).unwrap();
        assert!(!look.closed);
        assert!(
            look.left.len() == 1 && look.left[0].contains("Demonstrate the result"),
            "{:?}",
            look.left
        );
        gh.closed.set(true);
        assert!(look_with(ISSUE, &gh).unwrap().closed);
        gh.offline.set(true);
        assert_eq!(look_with(ISSUE, &gh).unwrap_err(), "GitHub did not answer");
        assert_eq!(issue_name("o/r#007").as_deref(), Some("o/r#7"));
        assert_eq!(issue_name("Version 7"), None);
    }
}
