// OpenClaude renderer.ts and tokenize.ts: https://github.com/Twigpine/openclaude/tree/2fb88b8/src/context/repoMap
use super::FileTags;

pub(super) fn render(files: &[FileTags], ranked: &[usize], max_tokens: usize) -> (String, usize, usize) {
    let enc = tiktoken::get_encoding("cl100k_base").expect("embedded cl100k_base vocabulary");
    let mut map = String::new();
    let (mut tokens, mut count) = (0, 0);
    let mut section = String::new();
    for &index in ranked {
        if tokens == max_tokens {
            break;
        }
        let file = &files[index];
        let mut defs: Vec<_> = file.tags.iter().filter(|t| t.definition).collect();
        if defs.is_empty() {
            continue;
        }
        defs.sort_by_key(|t| t.line);
        section.clear();
        section.push_str(&file.path);
        section.push(':');
        let mut last = 0;
        for def in defs {
            if def.line > last + 1 {
                section.push_str("\n⋮");
            }
            section.push_str("\n  ");
            section.push_str(&def.signature);
            last = def.line;
            if section.len() > 50_000 {
                break;
            }
        }
        section.push_str("\n⋮");
        // Count whole sections separately as upstream does. The extra byte
        // ceiling keeps the RPC bounded without slicing a signature in half.
        if map.len() + usize::from(count > 0) + section.len() > 50_000 {
            continue;
        }
        let cost = enc.count(&section);
        if tokens + cost > max_tokens {
            continue;
        }
        if count > 0 {
            map.push('\n');
        }
        map.push_str(&section);
        tokens += cost;
        count += 1;
    }
    (map, tokens, count)
}

#[test]
fn oversized_ranked_file_does_not_hide_later_fitting_definitions() {
    let tag = |signature: &str, line, definition| super::Tag {
        name: signature.into(),
        definition,
        line,
        signature: signature.into(),
    };
    let files = [
        FileTags {
            path: "small.rs".into(),
            tags: vec![tag("fn b()", 4, true), tag("call()", 2, false), tag("fn a()", 1, true)],
        },
        FileTags {
            path: "big.rs".into(),
            tags: vec![tag(&"x;".repeat(128), 1, true)],
        },
    ];
    let expected = "small.rs:\n  fn a()\n⋮\n  fn b()\n⋮";
    let budget = tiktoken::get_encoding("cl100k_base").unwrap().count(expected);
    assert_eq!(render(&files, &[1, 0], budget), (expected.into(), budget, 1));
    assert_eq!(render(&files, &[1, 0], budget - 1).2, 0);
}
