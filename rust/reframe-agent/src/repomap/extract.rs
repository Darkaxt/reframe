//! OpenClaude 2fb88b8 context/repoMap/{gitFiles,parser,symbolExtractor}.ts.
//! Queries copied from https://github.com/Twigpine/openclaude/tree/2fb88b8/src/context/repoMap/queries
use super::{active, Tag};
use std::{collections::HashSet, sync::atomic::AtomicBool};
use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

pub(super) fn grammar(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "py" => "python",
        "rs" => "rust",
        "go" => "go",
        "java" => "java",
        "c" => "c",
        "h" | "hh" | "hpp" | "hxx" | "cc" | "cpp" | "cxx" => "cpp",
        _ => return None,
    })
}

pub(super) struct Extractor {
    parser: Parser,
    query: Query,
}
impl Extractor {
    pub fn new(kind: &str) -> Result<Self, String> {
        let (language, source): (Language, &str) = match kind {
            "typescript" => (
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                include_str!("queries/typescript-tags.scm"),
            ),
            "tsx" => (
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                include_str!("queries/typescript-tags.scm"),
            ),
            "javascript" => (
                tree_sitter_javascript::LANGUAGE.into(),
                include_str!("queries/javascript-tags.scm"),
            ),
            "python" => (
                tree_sitter_python::LANGUAGE.into(),
                include_str!("queries/python-tags.scm"),
            ),
            "go" => (tree_sitter_go::LANGUAGE.into(), include_str!("queries/go-tags.scm")),
            "java" => (tree_sitter_java::LANGUAGE.into(), include_str!("queries/java-tags.scm")),
            "rust" => (tree_sitter_rust::LANGUAGE.into(), include_str!("queries/rust-tags.scm")),
            "c" => (tree_sitter_c::LANGUAGE.into(), include_str!("queries/c-tags.scm")),
            "cpp" => (tree_sitter_cpp::LANGUAGE.into(), include_str!("queries/cpp-tags.scm")),
            _ => return Err("Unsupported grammar".into()),
        };
        let mut parser = Parser::new();
        parser
            .set_language(&language)
            .map_err(|e| format!("{kind} grammar: {e}"))?;
        let query = Query::new(&language, source).map_err(|e| format!("{kind} query: {e}"))?;
        Ok(Self { parser, query })
    }
    pub fn tags(&mut self, source: &str, remaining: &mut usize, cancel: &AtomicBool) -> Result<Vec<Tag>, String> {
        use std::ops::ControlFlow;
        let progress = || {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let bytes = source.as_bytes();
        let tree = self
            .parser
            .parse_with_options(
                &mut |offset, _| bytes.get(offset..).unwrap_or_default(),
                None,
                Some(tree_sitter::ParseOptions::new().progress_callback(&mut |_| progress())),
            )
            .ok_or("Source parser interrupted")?;
        let lines: Vec<_> = source.split('\n').collect();
        let mut seen = HashSet::new();
        let mut tags = Vec::new();
        let mut cursor = QueryCursor::new();
        let mut query_progress = |_: &tree_sitter::QueryCursorState| progress();
        let mut matches = cursor.matches_with_options(
            &self.query,
            tree.root_node(),
            bytes,
            tree_sitter::QueryCursorOptions::new().progress_callback(&mut query_progress),
        );
        while let Some(m) = matches.next() {
            active(cancel)?;
            let Some((kind, node)) = m.captures().iter().rev().find_map(|c| {
                let kind = self.query.capture_names()[c.index as usize];
                (kind.starts_with("name.definition.") || kind.starts_with("name.reference.")).then_some((kind, c.node))
            }) else {
                continue;
            };
            let name = source.get(node.byte_range()).ok_or("Invalid parser range")?;
            let row = node.start_position().row;
            if name.is_empty() || !seen.insert((kind, name, row)) {
                continue;
            }
            let definition = kind.starts_with("name.definition.");
            let signature = if definition {
                lines.get(row).ok_or("Invalid parser row")?.trim_end()
            } else {
                ""
            };
            *remaining = remaining
                .checked_sub(128 + name.len() + signature.len())
                .ok_or("RepoMap symbol budget exceeded")?;
            tags.push(Tag {
                name: name.into(),
                definition,
                line: row + 1,
                signature: signature.into(),
            });
        }
        drop(matches);
        active(cancel)?;
        if cursor.did_exceed_match_limit() {
            return Err("RepoMap query match limit exceeded".into());
        }
        Ok(tags)
    }
}

#[test]
fn native_grammars_accept_pinned_queries() {
    for (path, source) in [
        ("a.ts", "export function Hero() {}"),
        ("a.tsx", "function Hero() { return <div/> }"),
        ("a.js", "function Hero() {}"),
        ("a.py", "def Hero(): pass"),
        ("a.rs", "fn Hero() {}"),
        ("a.go", "package main\nfunc Hero() {}"),
        ("a.java", "class Hero {}"),
        ("a.c", "void Hero(void) {}"),
        ("a.hpp", "class Hero {}; "),
    ] {
        let mut parser = Extractor::new(grammar(path).unwrap()).unwrap();
        let tags = parser.tags(source, &mut 4096, &AtomicBool::new(false)).unwrap();
        assert!(tags.iter().any(|t| t.definition && t.name == "Hero"), "{path}");
    }
}
