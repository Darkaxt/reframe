//! Function lengths by simple per-language heuristics: brace depth from a signature line, indentation for Python.
//! Good enough to find a function over the limit, not a parser.

use super::rules::extension;

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Rust,
    Go,
    Kotlin,
    Swift,
    Python,
    /// C, C++, C#, Java, Scala, Dart: a signature has a return type or modifier before the name.
    CLike,
    /// JavaScript, TypeScript, PHP, PowerShell: `function` or a bare `name(...) {` method.
    Script,
}

fn lang(path: &str) -> Option<Lang> {
    Some(match extension(path).as_str() {
        "rs" => Lang::Rust,
        "go" => Lang::Go,
        "kt" | "kts" => Lang::Kotlin,
        "swift" => Lang::Swift,
        "py" | "pyw" => Lang::Python,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "cs" | "java" | "scala" | "dart" | "groovy" => Lang::CLike,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "php" | "ps1" | "psm1" => Lang::Script,
        _ => return None,
    })
}

const NOT_NAMES: &[&str] = &[
    "if",
    "for",
    "foreach",
    "while",
    "switch",
    "catch",
    "using",
    "lock",
    "return",
    "else",
    "do",
    "try",
    "new",
    "throw",
    "await",
    "yield",
    "case",
    "when",
    "fixed",
    "checked",
    "unchecked",
    "sizeof",
    "typeof",
    "nameof",
    "default",
    "base",
    "this",
    "super",
    "var",
    "let",
    "const",
    "assert",
    "match",
    "loop",
    "with",
    "synchronized",
    "elif",
    "in",
    "is",
    "as",
    "delete",
    "void",
];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The identifier ending `text`, without generic arguments (`Foo<T>`), and the character before it.
fn trailing_ident(text: &str) -> (String, Option<char>) {
    let mut text = text.trim_end();
    if text.ends_with('>') {
        let mut depth = 0;
        for (i, c) in text.char_indices().rev() {
            match c {
                '>' => depth += 1,
                '<' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                text = text[..i].trim_end();
                break;
            }
        }
    }
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident(*c))
        .last()
        .map_or(text.len(), |(i, _)| i);
    (text[start..].to_string(), text[..start].chars().last())
}

/// `fn`, `func`, `fun`, `function`, `def`: the name after the keyword (skipping a Go receiver and generic
/// parameters), when the keyword starts a token and nothing assigned it.
fn keyword_name(line: &str, keyword: &str) -> Option<String> {
    let mut search = 0;
    while let Some(found) = line[search..].find(keyword) {
        let at = search + found;
        search = at + keyword.len();
        let before_ok = at == 0 || line[..at].ends_with(' ');
        if !before_ok || line[..at].contains('=') || line[..at].contains('"') {
            continue;
        }
        let mut rest = line[at + keyword.len()..].trim_start();
        if rest.starts_with('(') && keyword == "func " {
            let close = rest.find(')')?;
            rest = rest[close + 1..].trim_start();
        }
        let head = rest.split('(').next().unwrap_or("");
        let (name, before) = trailing_ident(head);
        let name = if name.is_empty() && before.is_none() {
            "<anonymous>".into()
        } else {
            name
        };
        if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        return Some(name);
    }
    None
}

/// A line that starts a function in a brace language, with the function's name.
fn signature(line: &str, lang: Lang) -> Option<String> {
    let first = line.chars().next()?;
    if !(first.is_alphabetic() || first == '_' || first == '$') {
        return None;
    }
    match lang {
        Lang::Rust => return keyword_name(line, "fn "),
        Lang::Go | Lang::Swift => return keyword_name(line, "func "),
        Lang::Kotlin => return keyword_name(line, "fun "),
        Lang::Python => return None,
        Lang::Script => {
            if let Some(name) = keyword_name(line, "function ") {
                return Some(name);
            }
        }
        Lang::CLike => {}
    }
    let paren = line.find('(')?;
    let before = &line[..paren];
    if before.contains('=') || before.contains('"') {
        return None;
    }
    // A type with a primary constructor (`class StateStore(string path)`) or a `new` expression is no function.
    let declares_type = before.split(|c: char| !is_ident(c)).any(|word| {
        matches!(
            word,
            "class" | "struct" | "record" | "interface" | "enum" | "union" | "namespace" | "new" | "extends"
        )
    });
    if declares_type {
        return None;
    }
    let first_word: String = line.chars().take_while(|c| is_ident(*c)).collect();
    if NOT_NAMES.contains(&first_word.as_str()) {
        return None;
    }
    let (name, prior) = trailing_ident(before);
    if name.is_empty() || NOT_NAMES.contains(&name.as_str()) || matches!(prior, Some('.') | Some(':')) {
        return None;
    }
    // A bare `name(...)` is a call in C-like code; there a signature has a type or modifier before the name.
    if lang == Lang::CLike && before.trim_end().len() == name.len() {
        return None;
    }
    Some(name)
}

/// The line with string contents, character-literal braces and `//` comments taken out, for brace counting.
fn code_of(line: &str) -> String {
    let line = line.replace("'{'", "''").replace("'}'", "''");
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => {
                    in_string = false;
                    out.push('"');
                }
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push('"');
            }
            '/' if chars.peek() == Some(&'/') => break,
            _ => out.push(c),
        }
    }
    out
}

/// A signature seen without its `{` yet.
struct Pending {
    name: String,
    start: usize,
    /// Parentheses still open: the parameter list goes on.
    parens: i64,
    /// Lines since the parameter list closed (a return type or where clause), at most three.
    after: usize,
    in_where: bool,
}

/// Every top-level function or method (functions nested in one are part of it) and its length in lines. None when the
/// language is not measured.
pub(super) fn functions(path: &str, text: &str) -> Option<Vec<(String, u64)>> {
    let lang = lang(path)?;
    if lang == Lang::Python {
        return Some(python_functions(text));
    }
    let mut out = Vec::new();
    let mut depth: i64 = 0;
    // (name, first line, depth before it, whether its body has opened)
    let mut current: Option<(String, usize, i64, bool)> = None;
    let mut pending: Option<Pending> = None;
    for (i, raw) in text.lines().enumerate() {
        let code = code_of(raw);
        let trimmed = code.trim();
        if current.is_none() {
            let parens = trimmed.matches('(').count() as i64 - trimmed.matches(')').count() as i64;
            let mut continued = false;
            if let Some(mut p) = pending.take() {
                if p.parens > 0 {
                    // Inside the parameter list, however many lines it takes.
                    continued = true;
                    p.parens += parens;
                    if p.parens <= 0 && trimmed.contains('{') {
                        current = Some((p.name, p.start, depth, false));
                    } else if p.parens > 0 || !(trimmed.contains(';') || trimmed.contains('}')) {
                        pending = Some(p);
                    }
                } else {
                    // After it: a return type, a where clause or the `{`; anything else was a call, not a signature.
                    let follows = p.in_where || ["{", "->", "where", ":", ")"].iter().any(|s| trimmed.starts_with(s));
                    if follows && !trimmed.contains(';') && p.after < 3 {
                        continued = true;
                        if trimmed.contains('{') {
                            current = Some((p.name, p.start, depth, false));
                        } else {
                            p.after += 1;
                            p.in_where |= trimmed.starts_with("where");
                            p.parens += parens;
                            pending = Some(p);
                        }
                    }
                }
            }
            if !continued {
                if let Some(name) = signature(trimmed, lang) {
                    if trimmed.contains('{') {
                        current = Some((name, i, depth, false));
                    } else if !trimmed.contains(';') {
                        pending = Some(Pending {
                            name,
                            start: i,
                            parens,
                            after: 0,
                            in_where: false,
                        });
                    }
                }
            }
        }
        for c in trimmed.chars() {
            match c {
                '{' => {
                    depth += 1;
                    if let Some(cur) = current.as_mut() {
                        if depth > cur.2 {
                            cur.3 = true;
                        }
                    }
                }
                '}' => {
                    depth -= 1;
                    let closed = current.as_ref().is_some_and(|cur| cur.3 && depth <= cur.2);
                    if closed {
                        let (name, start, _, _) = current.take().unwrap_or_default();
                        out.push((name, (i - start + 1) as u64));
                    }
                }
                _ => {}
            }
        }
    }
    Some(out)
}

fn python_functions(text: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    // (name, first line, indentation, last non-blank line)
    let mut current: Option<(String, usize, usize, usize)> = None;
    for (i, raw) in text.lines().enumerate() {
        let trimmed = raw.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - trimmed.len();
        if let Some(cur) = current.as_mut() {
            if indent > cur.2 {
                cur.3 = i;
                continue;
            }
            let (name, start, _, last) = current.take().unwrap_or_default();
            out.push((name, (last - start + 1) as u64));
        }
        let def = trimmed.strip_prefix("async ").unwrap_or(trimmed);
        if let Some(rest) = def.strip_prefix("def ") {
            let name: String = rest.chars().take_while(|c| is_ident(*c)).collect();
            current = Some((name, i, indent, i));
        }
    }
    if let Some((name, start, _, last)) = current {
        out.push((name, (last - start + 1) as u64));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_by_language() {
        let rust = "impl A {\n    pub fn short(&self) -> u8 { 1 }\n\n    pub(crate) async fn long(\n        a: u8,\n    ) -> u8 {\n        let s = \"}\";\n        if a > 0 {\n            return 1;\n        }\n        match a {\n            Some(x) => { x }\n        }\n    }\n}\nfn free() {}\n";
        assert_eq!(
            functions("a.rs", rust).unwrap(),
            vec![("short".into(), 1), ("long".into(), 11), ("free".into(), 1)]
        );
        let cs = "public class A\n{\n    public void Foo(int x)\n    {\n        if (x > 0)\n        {\n            x++;\n        }\n    }\n    public int Bar() => 1;\n    private static List<int> Baz<T>(T t) { return new List<int>(); }\n}\n";
        assert_eq!(
            functions("A.cs", cs).unwrap(),
            vec![("Foo".into(), 7), ("Baz".into(), 1)]
        );
        let py = "import x\n\nclass A:\n    def f(self):\n        a = 1\n\n        return a\n\n    async def g(self):\n        pass\n\ndef h():\n    return 2\n";
        assert_eq!(
            functions("a.py", py).unwrap(),
            vec![("f".into(), 4), ("g".into(), 2), ("h".into(), 2)]
        );
        let ts = "export function run(a: number): number {\n  return a;\n}\nclass B {\n  method(x) {\n    if (x) {\n      call(x);\n    }\n  }\n}\n";
        assert_eq!(
            functions("a.ts", ts).unwrap(),
            vec![("run".into(), 3), ("method".into(), 5)]
        );
        let go = "func (s *Server) Handle(w http.ResponseWriter) {\n\tw.Write(nil)\n}\n";
        assert_eq!(functions("a.go", go).unwrap(), vec![("Handle".into(), 3)]);
        assert!(functions("a.md", "text").is_none());
        // A primary-constructor class is a type, not a function; its methods are.
        let primary = "public sealed class Store(string path)\n{\n    public void Save()\n    {\n    }\n}\n";
        assert_eq!(functions("S.cs", primary).unwrap(), vec![("Save".into(), 3)]);
        // A call without a semicolon does not claim the class after it.
        let call = "setup(app)\nclass C {\n  run() {\n  }\n}\n";
        assert_eq!(functions("c.ts", call).unwrap(), vec![("run".into(), 2)]);
        // A long parameter list is followed to its `{`.
        let params = format!(
            "pub fn request(\n{}) -> Result<(), String> {{\n    Ok(())\n}}\n",
            "    a: [u8; 4],\n".repeat(8)
        );
        assert_eq!(functions("r.rs", &params).unwrap(), vec![("request".into(), 12)]);
    }
}
