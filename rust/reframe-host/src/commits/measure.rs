//! Asks git, once for each new commit, what the commit changed: its own lines per class.

use std::io::{BufReader, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use super::patch::{self, Changed, Patch};
use super::record::{Classes, Operation};
use crate::size_report::{excluded, extension, git_with, is_test, parse_config, Limits, CONFIG};

/// For all of a commit's questions. Nothing waits for them.
const BUDGET: Duration = Duration::from_secs(60);
/// A larger file is one binary file to git: nobody wrote its lines.
const LARGE: &str = "core.bigFileThreshold=16m";
const ATTRIBUTE: &str = "reframe-class";
const TEXT_EXTENSIONS: [&str; 4] = ["md", "txt", "rst", "adoc"];
const TEXT_NAMES: [&str; 5] = ["license", "licence", "notice", "changelog", "copying"];

#[derive(Debug, Default)]
pub(super) struct Measured {
    pub parents: Vec<String>,
    /// None for a merge: it is no change that is copied.
    pub patch: Option<String>,
    pub lines: Classes,
    /// The files with own lines of product code or tests.
    pub code: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Excluded,
    Tests,
    Text,
    Version,
    Product,
}

/// `git`: the repository's shared git folder, which is still there when the checkout is gone.
pub(super) fn measure(git: &Path, commit: &str, operation: Operation, replaced: &str) -> Result<Measured, String> {
    let deadline = Instant::now() + BUDGET;
    // For a merge only what differs from git's own merge; for others their diff.
    let whole = changes(git, &["show", "--remerge-diff", "--format=%P", commit], deadline)?;
    let own = match operation {
        // The empty format's line stands for the parents.
        Operation::Amend => Some(changes(git, &["diff", replaced, commit], deadline)?),
        _ => None,
    };
    let files = own.map_or(whole.files, |own| own.files);
    let classes = classes(git, commit, &files, deadline)?;
    let mut measured = Measured {
        patch: whole.id.filter(|_| whole.parents.len() < 2),
        parents: whole.parents,
        ..Measured::default()
    };
    for (file, class) in files.into_iter().zip(classes) {
        let lines = match class {
            Class::Excluded => &mut measured.lines.excluded,
            Class::Tests => &mut measured.lines.tests,
            Class::Text => &mut measured.lines.text,
            Class::Version => &mut measured.lines.version,
            Class::Product => &mut measured.lines.product,
        };
        lines.add(file.lines);
        if matches!(class, Class::Tests | Class::Product) {
            measured.code.push(file.path);
        }
    }
    Ok(measured)
}

fn changes(git: &Path, what: &[&str], deadline: Instant) -> Result<Patch, String> {
    let (command, rest) = what.split_first().ok_or("no command")?;
    let mut args = vec!["-c", LARGE, command];
    args.extend([
        "-U0",
        "--inter-hunk-context=0",
        "-M",
        "--full-index",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
    ]);
    let is_show = *command == "show";
    if is_show {
        args.extend(["--no-notes", "--no-show-signature"]);
    }
    args.extend(rest);
    args.push("--");
    git_with(git, &args, None, deadline, move |out| {
        if is_show {
            patch::read(BufReader::new(out))
        } else {
            patch::read(BufReader::new((&b"\n"[..]).chain(out)))
        }
    })?
    .map_err(|e| e.to_string())
}

fn classes(git: &Path, commit: &str, files: &[Changed], deadline: Instant) -> Result<Vec<Class>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    // A commit without the file has the defaults, as one whose file has a mistake.
    let config = ask(git, &["show", &format!("{commit}:{CONFIG}")], None, deadline).unwrap_or_default();
    let limits = parse_config(&String::from_utf8_lossy(&config)).unwrap_or_default();
    let mut paths = Vec::new();
    for file in files {
        paths.extend(file.path.as_bytes());
        paths.push(0);
    }
    let source = format!("--source={commit}");
    let args = ["--work-tree=.", "check-attr", &source, "--stdin", "-z", ATTRIBUTE];
    // A git before 2.40 cannot read them from a commit: the paths tell.
    let said = ask(git, &args, Some(paths), deadline).unwrap_or_default();
    // `<path> <attribute> <value>` for each path in turn.
    let mut values = said.split(|&b| b == 0).skip(2).step_by(3);
    Ok(files
        .iter()
        .map(|file| {
            let value = values.next().unwrap_or_default();
            class(&limits, file, &String::from_utf8_lossy(value))
        })
        .collect())
}

pub(super) fn ask(git: &Path, args: &[&str], input: Option<Vec<u8>>, deadline: Instant) -> Result<Vec<u8>, String> {
    git_with(git, args, input, deadline, |mut out| {
        let mut bytes = Vec::new();
        out.read_to_end(&mut bytes).map(|_| bytes)
    })?
    .map_err(|e| e.to_string())
}

/// The first that fits; the repository's own word before all.
fn class(limits: &Limits, file: &Changed, said: &str) -> Class {
    match said {
        "excluded" => return Class::Excluded,
        "tests" => return Class::Tests,
        "text" => return Class::Text,
        "version" => return Class::Version,
        "product" => return Class::Product,
        _ => {}
    }
    let name = file.path.rsplit('/').next().unwrap_or_default().to_lowercase();
    let stem = name.split(['.', '-', '_']).next().unwrap_or_default();
    if excluded(limits, &file.path) {
        Class::Excluded
    } else if is_test(&file.path) {
        Class::Tests
    } else if TEXT_EXTENSIONS.contains(&extension(&file.path).as_str())
        || TEXT_NAMES.contains(&stem) && !name.contains('.')
    {
        Class::Text
    } else if file.version {
        Class::Version
    } else {
        Class::Product
    }
}

#[cfg(test)]
mod tests {
    use super::super::record::Lines;
    use super::super::tests::{git, Folder};
    use super::*;

    fn head(repo: &Path) -> String {
        git(repo, &["rev-parse", "HEAD"])
    }

    fn measured(repo: &Path, operation: Operation, replaced: &str) -> Measured {
        measure(&repo.join(".git"), &head(repo), operation, replaced).unwrap()
    }

    #[test]
    fn each_file_counts_in_the_first_class_that_fits() {
        let repo = Folder::repository();
        for (path, text) in [
            ("src/a.rs", "1\n2\n"),
            ("build.ps1", "1\n"),
            ("tests/readme.md", "1\n"),
            ("Cargo.lock", "1\n"),
            ("docs/a.MD", "1\n2\n3\n"),
            ("LICENSE-MIT", "1\n"),
            ("license.rs", "1\n"),
            ("data/a.json", "1\n"),
            ("data/é b.json", "1\n"),
            ("own/a.rs", "1\n"),
            (".gitattributes", "data/** reframe-class=excluded\n"),
            (".audit-size.toml", "exclude = [\"own/\"]\n"),
            ("app.toml", "name = 1\nversion = \"1.2.3\"\n"),
        ] {
            repo.write(path, text);
        }
        repo.commit("files");
        let lines = measured(&repo.0, Operation::Commit, "").lines;
        assert_eq!(lines.product, Lines(2 + 1 + 1 + 1 + 2, 0));
        assert_eq!(lines.tests, Lines(1, 0));
        assert_eq!(lines.text, Lines(3 + 1, 0));
        // The lock file, both of data, own and the configuration itself.
        assert_eq!(lines.excluded, Lines(5, 0));
        repo.write("app.toml", "name = 1\nversion = \"1.3.0\"\n");
        repo.write("src/a.rs", "1\n");
        repo.commit("version");
        let now = measured(&repo.0, Operation::Commit, "");
        assert_eq!((now.lines.version, now.lines.product), (Lines(1, 1), Lines(0, 1)));
        assert_eq!(now.code, ["src/a.rs"]);
    }

    #[test]
    fn a_merge_an_amend_and_a_copy_have_only_their_own_lines() {
        let repo = Folder::repository();
        repo.write("a.rs", "1\n2\n");
        repo.commit("base");
        git(&repo.0, &["switch", "-qc", "topic"]);
        repo.write("b.rs", "1\n2\n3\n");
        repo.commit("topic");
        let topic = measured(&repo.0, Operation::Commit, "");
        git(&repo.0, &["switch", "-q", "main"]);
        repo.write("c.rs", "1\n");
        repo.commit("main");
        git(&repo.0, &["merge", "-q", "topic"]);
        let clean = measured(&repo.0, Operation::Merge, "");
        assert_eq!((clean.parents.len(), clean.lines), (2, Classes::default()));
        assert_eq!(clean.patch, None);

        git(&repo.0, &["switch", "-q", "topic"]);
        repo.write("c.rs", "2\n");
        repo.commit("conflict");
        git(&repo.0, &["switch", "-q", "main"]);
        assert!(!super::super::tests::try_git(&repo.0, &["merge", "-q", "topic"]));
        repo.write("c.rs", "both\n");
        repo.commit("resolved");
        let resolved = measured(&repo.0, Operation::Merge, "").lines.product;
        assert_eq!(resolved.0, 1, "{resolved:?}");

        let before = head(&repo.0);
        repo.write("d.rs", "1\n2\n");
        repo.commit("work");
        let work = head(&repo.0);
        assert_eq!(git(&repo.0, &["rev-parse", "HEAD^"]), before);
        repo.write("d.rs", "1\n2\n3\n");
        git(&repo.0, &["commit", "-qam", "again", "--amend"]);
        let amend = measured(&repo.0, Operation::Amend, &work);
        assert_eq!((amend.lines.product, amend.parents), (Lines(1, 0), vec![before]));

        git(&repo.0, &["switch", "-qc", "other", "main~3"]);
        git(&repo.0, &["cherry-pick", "topic~1"]);
        let copy = measured(&repo.0, Operation::CherryPick, "");
        assert!(copy.patch.is_some());
        assert_eq!(copy.patch, topic.patch);
    }

    #[test]
    fn a_huge_commit_is_measured_within_its_time() {
        let repo = Folder::repository();
        let mut stream = b"commit refs/heads/huge\ncommitter T <t@example.invalid> 1 +0000\ndata 0\n".to_vec();
        for n in 0..5_000 {
            stream.extend(format!("M 100644 inline src/{n}.rs\ndata 2\nx\n\n").bytes());
        }
        let large = 100 << 20;
        stream.extend(format!("M 100644 inline large.rs\ndata {large}\n").bytes());
        stream.resize(stream.len() + large, b'\n');
        stream.push(b'\n');
        let deadline = Instant::now() + Duration::from_secs(120);
        ask(&repo.0, &["fast-import", "--quiet"], Some(stream), deadline).unwrap();
        let commit = git(&repo.0, &["rev-parse", "huge"]);
        let measured = measure(&repo.0.join(".git"), &commit, Operation::Commit, "").unwrap();
        assert_eq!(measured.lines.product, Lines(5_000, 0));
    }
}
