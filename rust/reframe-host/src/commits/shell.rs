//! The git commands a shell command runs, as far as its text tells: only words where a command stands, never those of a
//! message, a search or a heredoc for another program.

use std::collections::HashMap;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;

use super::places::{absolute, tidy};

/// Git's subcommands that make commits.
const COMMITTING: [&str; 7] = ["commit", "merge", "pull", "cherry-pick", "rebase", "revert", "am"];
/// Git's own options with a value of their own.
const WITH_VALUE: [&str; 6] = ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"];
/// Words that may stand before a command.
const BEFORE: [&str; 15] = [
    "{", "!", "if", "then", "else", "elif", "do", "while", "until", "time", "exec", "command", "env", "nohup", "sudo",
];
const SHELLS: [&str; 6] = ["bash", "sh", "zsh", "pwsh", "powershell", "cmd"];
/// Shells started by shells are followed this far.
const MAX_DEPTH: usize = 3;

/// A git operation of a command that makes commits, and the folder it runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Operation {
    /// None when the text does not tell: a variable from elsewhere, a loop.
    pub folder: Option<PathBuf>,
    /// A `git merge --squash`: git's log calls its commit an ordinary one.
    pub squash: bool,
}

/// The git operations that make commits in a command started in `cwd`.
pub(super) fn operations(command: &str, cwd: &str) -> Vec<Operation> {
    let mut found = Vec::new();
    if command.contains("git") {
        let shell = Shell {
            folder: absolute(cwd),
            ..Shell::default()
        };
        in_text(command, shell, 0, &mut found);
    }
    found
}

/// What a shell knows where a command of its text stands.
#[derive(Clone, Default)]
struct Shell {
    folder: Option<PathBuf>,
    /// The folders of `pushd`.
    left: Vec<Option<PathBuf>>,
    values: HashMap<String, String>,
}

impl Shell {
    /// Keeps the values a command's words give: `NAME=value`, PowerShell's `$name = 'value'`. Of a loop's name none is known.
    fn assign(&mut self, words: &[String]) {
        let word = |at: usize| words.get(at).map(String::as_str);
        let at = match word(0) {
            Some("for") => return self.forget(&words[1..words.len().min(2)]),
            Some("export" | "declare" | "local" | "readonly") => 1,
            _ => 0,
        };
        if let (Some(name), Some("=")) = (word(at).and_then(|w| w.strip_prefix('$')), word(at + 1)) {
            return self.keep(name, word(at + 2).unwrap_or_default());
        }
        for (name, value) in words[at.min(words.len())..].iter().map_while(|word| assignment(word)) {
            self.keep(name, value);
        }
    }

    fn keep(&mut self, name: &str, value: &str) {
        match self.expand(value) {
            Some(value) => self.values.insert(name.to_owned(), value),
            None => self.values.remove(name),
        };
    }

    fn forget(&mut self, names: &[String]) {
        names.iter().for_each(|name| drop(self.values.remove(name)));
    }

    /// The word with its variables filled in; None when one is not known.
    fn expand(&self, word: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = word;
        while let Some((before, after)) = rest.split_once('$') {
            out.push_str(before);
            let (name, next) = match after.strip_prefix('{') {
                Some(inner) => inner.split_once('}')?,
                None => {
                    let end = after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
                    after.split_at(end.unwrap_or(after.len()))
                }
            };
            out.push_str(self.values.get(name)?);
            rest = next;
        }
        out.push_str(rest);
        Some(out)
    }

    /// The folder a path leads to from this one.
    fn there(&self, folder: Option<&Path>, path: &str) -> Option<PathBuf> {
        let path = self.expand(path).filter(|path| !path.contains(['%', '*', '?']))?;
        absolute(&path).or_else(|| {
            let relative = !path.starts_with(['/', '\\', '~']) && !path.contains(':');
            Some(tidy(&folder.filter(|_| relative)?.join(&path)))
        })
    }

    /// `cd` and its like: to the first word that is no option. Without one, or for `-`, it is not known where to.
    fn go(&mut self, words: &[String]) {
        let option = |word: &&String| word.len() > 1 && word.starts_with('-') || word.eq_ignore_ascii_case("/d");
        let to = words.iter().find(|word| !option(word)).filter(|word| *word != "-");
        self.folder = to.and_then(|to| self.there(self.folder.as_deref(), to));
    }

    fn git(&self, words: &[String]) -> Option<Operation> {
        let mut folder = self.folder.clone();
        let mut own = self.values.get("GIT_WORK_TREE").or(self.values.get("GIT_DIR")).cloned();
        let mut at = 0;
        while words.get(at)?.starts_with('-') {
            let (name, value) = match words[at].split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None if WITH_VALUE.contains(&words[at].as_str()) => {
                    at += 1;
                    (words[at - 1].as_str(), words.get(at).map(String::as_str))
                }
                None => (words[at].as_str(), None),
            };
            match (name, value) {
                ("-C", Some(path)) => folder = self.there(folder.as_deref(), path),
                ("--work-tree" | "--git-dir", Some(path)) => own = Some(path.to_owned()),
                _ => {}
            }
            at += 1;
        }
        if let Some(own) = own {
            folder = self.there(folder.as_deref(), &own);
        }
        let words = &words[at..];
        COMMITTING.contains(&words[0].as_str()).then(|| Operation {
            folder,
            squash: words[0] == "merge" && words.iter().any(|word| word == "--squash"),
        })
    }
}

fn in_text(text: &str, mut shell: Shell, depth: usize, found: &mut Vec<Operation>) {
    // What a command between round brackets changes ends with them.
    let mut outer = Vec::new();
    for part in parts(text) {
        match part.after {
            Some('(') => outer.push(shell.clone()),
            Some(')') => shell = outer.pop().unwrap_or(shell),
            _ => {}
        }
        shell.assign(&part.words);
        let words = command_of(&part.words);
        let Some(first) = words.first() else {
            continue;
        };
        let name = first
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "git" => found.extend(shell.git(&words[1..])),
            "cd" | "chdir" | "sl" | "set-location" => shell.go(&words[1..]),
            "pushd" | "push-location" => {
                shell.left.push(shell.folder.clone());
                shell.go(&words[1..]);
            }
            "popd" | "pop-location" => shell.folder = shell.left.pop().flatten(),
            "read" => shell.forget(&words[1..]),
            name if SHELLS.contains(&name) && depth < MAX_DEPTH => {
                let given = words.iter().position(|word| {
                    let word = word.to_ascii_lowercase();
                    matches!(word.as_str(), "/c" | "-command")
                        || word.starts_with('-') && !word.starts_with("--") && word.ends_with('c')
                });
                if let Some(at) = given {
                    in_text(&words[at + 1..].join(" "), shell.clone(), depth + 1, found);
                }
                for input in &part.input {
                    in_text(input, shell.clone(), depth + 1, found);
                }
            }
            _ => {}
        }
    }
}

/// `NAME=value`, also `$name=value`.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let name = name.strip_prefix('$').unwrap_or(name);
    let named = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    named.then_some((name, value))
}

/// The words from the command on, without assignments and what may stand before it.
fn command_of(words: &[String]) -> &[String] {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if word == "timeout" {
            at += 1;
            while words
                .get(at)
                .is_some_and(|w| w.starts_with(|c: char| c == '-' || c.is_ascii_digit()))
            {
                at += 1;
            }
        } else if assignment(word).is_some() || BEFORE.contains(&word.as_str()) {
            at += 1;
        } else {
            break;
        }
    }
    &words[at..]
}

/// One command of a text, between the separators.
#[derive(Default)]
struct Part {
    /// The separator before it.
    after: Option<char>,
    words: Vec<String>,
    /// The bodies of its heredocs.
    input: Vec<String>,
}

fn parts(text: &str) -> Vec<Part> {
    let mut parts = vec![Part::default()];
    let mut chars = text.chars().peekable();
    // A word of `""` is one too.
    let mut word: Option<String> = None;
    // The heredocs whose bodies begin at the next line: the part each belongs to and its end.
    let mut waiting: Vec<(usize, String)> = Vec::new();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        match c {
            '"' | '\'' => {
                let block = word.as_deref() == Some("@") && matches!(next, Some('\n' | '\r'));
                let quoted = if block {
                    until_line(&mut chars, &format!("{c}@"), false)
                } else {
                    chars.by_ref().take_while(|&other| other != c).collect()
                };
                word.get_or_insert_default().push_str(&quoted);
            }
            // The line goes on.
            '\\' | '`' if matches!(next, Some('\n' | '\r')) => {
                while chars.next_if(|c| matches!(c, '\n' | '\r')).is_some() {}
                end_word(&mut parts, &mut word);
            }
            '#' if word.is_none() => while chars.next_if(|&c| c != '\n').is_some() {},
            '<' if next == Some('<') => {
                chars.next();
                end_word(&mut parts, &mut word);
                if chars.next_if_eq(&'<').is_none() {
                    chars.next_if_eq(&'-');
                    while chars.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
                    let mut end = String::new();
                    while let Some(c) = chars.next_if(|c| !c.is_whitespace() && !";&|<>()".contains(*c)) {
                        end.push(c);
                    }
                    waiting.push((parts.len() - 1, end.replace(['"', '\'', '\\'], "")));
                }
            }
            '\n' | ';' | '&' | '|' | '(' | ')' | '`' => {
                end_word(&mut parts, &mut word);
                parts.push(Part {
                    after: Some(c),
                    ..Part::default()
                });
                if c == '\n' {
                    for (part, end) in waiting.drain(..) {
                        let body = until_line(&mut chars, &end, true);
                        parts[part].input.push(body);
                    }
                }
            }
            _ if c.is_whitespace() => end_word(&mut parts, &mut word),
            // PowerShell: `{git commit}`
            '{' if word.is_none() => {}
            _ => word.get_or_insert_default().push(c),
        }
    }
    end_word(&mut parts, &mut word);
    parts
}

fn end_word(parts: &mut [Part], word: &mut Option<String>) {
    if let (Some(word), Some(part)) = (word.take(), parts.last_mut()) {
        part.words.push(word);
    }
}

/// The text up to the line that is `end`, or that begins with it.
fn until_line(chars: &mut Peekable<Chars>, end: &str, whole: bool) -> String {
    let mut body = String::new();
    while chars.peek().is_some() {
        let mut line = String::new();
        if !whole {
            // What follows the end on its line is the command's again.
            for expected in end.chars() {
                match chars.next_if_eq(&expected) {
                    Some(c) => line.push(c),
                    None => break,
                }
            }
            if line == end {
                break;
            }
        }
        line.extend(chars.by_ref().take_while(|&c| c != '\n'));
        if whole && line.trim() == end {
            break;
        }
        body.push_str(&line);
        body.push('\n');
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_committing_operation_counts_only_where_a_command_stands() {
        for command in [
            "git commit -m x",
            "cd /e/x && git -C 'a b' -c user.name=log commit -qm x",
            r#""C:/Program Files/Git/bin/git.exe" --no-pager cherry-pick abc"#,
            "x=$(git merge main)",
            "GIT_EDITOR=true timeout 60 git rebase main",
            "bash -lc \"cd /e/x && git pull\"",
            "bash <<'EOF'\ncd x\ngit am a.patch\nEOF",
            "if ($?) {git revert abc}",
            "git \\\n  commit",
            "cat > a <<EOF\ntext\nEOF\ngit commit -F a",
            "$m = @'\nit's done\n'@; git commit -m $m",
            "for i in 1 2; do git commit -m $i; done",
        ] {
            assert_eq!(operations(command, "C:/").len(), 1, "{command}");
        }
        for command in [
            "grep -rn \"git commit\" .",
            "grep 'x; git commit' a",
            "echo git commit",
            "while true; do git log -1; git status; sleep 5; done",
            "git log --grep commit",
            "git -c alias.x=commit -C commit status",
            "cat > notes <<'EOF'\ngit commit\nEOF",
            "# git commit\nls",
            "gh pr merge 5 --squash",
            "$t = @'\ngit commit\n'@; echo $t",
            "cd a && ./all.sh",
        ] {
            assert!(operations(command, "C:/").is_empty(), "{command}");
        }
    }

    #[test]
    fn a_squash_merge_is_seen_in_the_command() {
        for (command, expected) in [
            ("git merge --squash topic && git commit -m x", true),
            ("cd a && git -C b merge topic --squash", true),
            ("gh pr merge 5 --squash", false),
            ("git status; gh pr merge 5 --squash", false),
            ("git merge topic", false),
        ] {
            let squashes = operations(command, "C:/").iter().any(|operation| operation.squash);
            assert_eq!(squashes, expected, "{command}");
        }
    }

    #[test]
    fn an_operation_has_the_folder_it_runs_in() {
        for (command, expected) in [
            ("git commit", "D:/w"),
            ("git -C /c/a commit; cat /c/b/x; git -C /c/b log", "c:/a"),
            ("cd /c/a && git log; cd ../b && git commit", "c:/b"),
            ("(cd C:/a && git status); git commit", "D:/w"),
            ("pushd C:/a; git status; popd; git commit", "D:/w"),
            ("git -C C:/a -C sub commit", "C:/a/sub"),
            ("git --git-dir=C:/a/.git --work-tree C:/a commit", "C:/a"),
            ("GIT_DIR=C:/a/.git git commit", "C:/a/.git"),
            ("D=C:/a; cd \"$D/sub\" && git commit", "C:/a/sub"),
            ("$d = 'C:\\a'; Set-Location -Path $d; git commit", "C:/a"),
            ("cmd /c \"cd /d C:\\a && git commit\"", "C:/a"),
            ("cd C:/a; bash -c 'cd b; git commit'", "C:/a/b"),
            ("bash <<'EOF'\ncd C:/a\ngit commit\nEOF", "C:/a"),
            ("for d in x y; do cd C:/$d; done; cd C:/a; git commit", "C:/a"),
        ] {
            let found = operations(command, "D:/w");
            assert_eq!(found.len(), 1, "{command}");
            assert_eq!(found[0].folder.as_deref(), Some(Path::new(expected)), "{command}");
        }
        for command in [
            "cd $ELSEWHERE && git commit",
            "for d in a b; do cd C:/$d && git commit; done",
            "D=C:/a; for D in x y; do git -C $D commit; done",
            "cd /tmp/x && git commit",
            "cd - && git commit",
            "cd $(cat where) && git commit",
        ] {
            let found = operations(command, "D:/w");
            assert_eq!((found.len(), &found[0].folder), (1, &None), "{command}");
        }
    }
}
