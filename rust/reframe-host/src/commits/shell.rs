//! The git commands a shell command runs, as far as its text tells: only words where a command stands, never those of a
//! message, a search or a heredoc for another program.

use std::iter::Peekable;
use std::str::Chars;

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

/// Whether the command names a git operation that makes commits.
pub(super) fn commits(command: &str) -> bool {
    any_git(command, &|words| COMMITTING.contains(&words[0].as_str()))
}

/// Whether the command has a `git merge --squash`: git's log calls its commit an ordinary one.
pub(super) fn squashes(command: &str) -> bool {
    any_git(command, &|words| {
        words[0] == "merge" && words.iter().any(|word| word == "--squash")
    })
}

/// Whether `is` holds for the subcommand and arguments of one of the command's git calls.
fn any_git(command: &str, is: &dyn Fn(&[String]) -> bool) -> bool {
    command.contains("git") && in_text(command, is, 0)
}

fn in_text(text: &str, is: &dyn Fn(&[String]) -> bool, depth: usize) -> bool {
    parts(text).iter().any(|part| {
        let words = command_of(&part.words);
        let Some(first) = words.first() else {
            return false;
        };
        let name = first
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        if name == "git" {
            return subcommand(&words[1..]).is_some_and(is);
        }
        if !SHELLS.contains(&name) || depth == MAX_DEPTH {
            return false;
        }
        let given = words.iter().position(|word| {
            let word = word.to_ascii_lowercase();
            matches!(word.as_str(), "/c" | "-command")
                || word.starts_with('-') && !word.starts_with("--") && word.ends_with('c')
        });
        given.is_some_and(|at| in_text(&words[at + 1..].join(" "), is, depth + 1))
            || part.input.iter().any(|input| in_text(input, is, depth + 1))
    })
}

/// The words from the command on, without assignments and what may stand before it.
fn command_of(words: &[String]) -> &[String] {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        let assigns = word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
        });
        if word == "timeout" {
            at += 1;
            while words
                .get(at)
                .is_some_and(|w| w.starts_with(|c: char| c == '-' || c.is_ascii_digit()))
            {
                at += 1;
            }
        } else if assigns || BEFORE.contains(&word.as_str()) {
            at += 1;
        } else {
            break;
        }
    }
    &words[at..]
}

fn subcommand(words: &[String]) -> Option<&[String]> {
    let mut at = 0;
    while words.get(at)?.starts_with('-') {
        at += if WITH_VALUE.contains(&words[at].as_str()) { 2 } else { 1 };
    }
    Some(&words[at..])
}

/// One command of a text, between the separators.
#[derive(Default)]
struct Part {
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
                parts.push(Part::default());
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
            assert!(commits(command), "{command}");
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
            assert!(!commits(command), "{command}");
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
            assert_eq!(squashes(command), expected, "{command}");
        }
    }
}
