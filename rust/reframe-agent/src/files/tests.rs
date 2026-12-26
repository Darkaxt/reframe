use super::*;

fn run(root: &Path, name: &str, input: &Value) -> Result<String, String> {
    Files::default().run(root, name, input)
}

fn read_media(root: &Path, input: &Value) -> Result<Option<Value>, String> {
    Files::default().read_media(root, input)
}

#[test]
fn notebook_edits_reject_unread_stale_outside_and_oversized_changes() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("work");
    fs::create_dir(&workspace).unwrap();
    let path = workspace.join("a.ipynb");
    let outside = dir.path().join("a.ipynb");
    let fixture = r#"{"nbformat":4,"nbformat_minor":4,"metadata":{},"cells":[{"cell_type":"markdown","metadata":{},"source":"before"}]}"#;
    fs::write(&path, fixture).unwrap();
    fs::write(&outside, fixture).unwrap();
    let mut files = Files::default();
    let read = json!({"file_path":path});
    let edit = json!({"notebook_path":path,"cell_id":"cell-0","new_source":"after"});
    assert!(files.run(&workspace, "NotebookEdit", &edit).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), fixture);
    files.read_media(&workspace, &read).unwrap();
    let changed = fixture.replace("before", "manual");
    fs::write(&path, &changed).unwrap();
    assert!(files.run(&workspace, "NotebookEdit", &edit).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    files.read_media(&workspace, &read).unwrap();
    let mut oversized = edit.clone();
    oversized["new_source"] = json!("\\".repeat(MAX_FILE / 2));
    assert!(files.run(&workspace, "NotebookEdit", &oversized).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    let mut escape = edit.clone();
    escape["notebook_path"] = json!(outside);
    assert!(files.run(&workspace, "NotebookEdit", &escape).is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), fixture);
    assert!(files
        .run(&workspace, "Write", &json!({"file_path":path,"content":"raw clobber"}))
        .is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
}

#[test]
fn notebook_edit_prefers_actual_ids_and_preserves_untouched_cells() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("a.ipynb");
    let untouched = json!({"id":"first","cell_type":"markdown","source":["line one\n","line two"],"metadata":{}});
    let fixture = json!({"nbformat":4,"nbformat_minor":5,"metadata":{"custom":"preserve"},"cells":[
        untouched,
        {"id":"cell-0","cell_type":"code","metadata":{"tag":1},"source":"old","execution_count":7,"outputs":[{"output_type":"stream","name":"stdout","text":"old output"}]}
    ]});
    fs::write(&path, fixture.to_string()).unwrap();
    let mut files = Files::default();
    let page = files.read_media(root, &json!({"file_path":path})).unwrap().unwrap();
    assert!(page[0]["text"].as_str().unwrap().contains("<cell id=\"cell-0\">old"));
    assert_eq!(
        files
            .run(
                root,
                "NotebookEdit",
                &json!({"notebook_path":path,"cell_id":"cell-0","new_source":"print(1)"})
            )
            .unwrap(),
        "Updated cell cell-0 with print(1)"
    );
    files.run(root, "NotebookEdit", &json!({"notebook_path":path,"cell_id":"cell-0","new_source":"# note","edit_mode":"insert","cell_type":"markdown"})).unwrap();
    let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(updated["metadata"], json!({"custom":"preserve"}));
    assert_eq!(updated["cells"][0], untouched);
    assert_eq!(
        updated["cells"][1],
        json!({"id":"cell-0","cell_type":"code","source":"print(1)","metadata":{"tag":1},"execution_count":null,"outputs":[]})
    );
    let inserted = &updated["cells"][2];
    assert_eq!(inserted["source"], "# note");
    assert_eq!(inserted["cell_type"], "markdown");
    let id = inserted["id"].as_str().unwrap();
    assert_ne!(id, "cell-0");
    assert_ne!(id, "first");
    files
        .run(
            root,
            "NotebookEdit",
            &json!({"notebook_path":path,"cell_id":id,"new_source":"","edit_mode":"delete"}),
        )
        .unwrap();
    let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(updated["cells"].as_array().unwrap().len(), 2);
}

#[test]
fn image_reads_emit_typed_base64_not_text() {
    let dir = tempfile::tempdir().unwrap();
    let fixtures: &[(&str, &str, &[u8])] = &[
        ("sample.PNG", "image/png", b"\x89PNG\r\n\x1a\n"),
        ("sample.jpeg", "image/jpeg", b"\xff\xd8\xff"),
        ("sample.webp", "image/webp", b"RIFF\x04\x00\x00\x00WEBP"),
        ("sample.gif", "image/gif", b"GIF89a"),
    ];
    for &(name, mime, signature) in fixtures {
        fs::write(dir.path().join(name), signature).unwrap();
        let content = read_media(dir.path(), &json!({"file_path":name})).unwrap().unwrap();
        assert_eq!(content.as_array().unwrap().len(), 1);
        let image = &content[0];
        assert_eq!(image["type"], "image");
        assert_eq!(image["source"]["type"], "base64");
        assert_eq!(image["source"]["media_type"].as_str(), Some(mime));
        assert_eq!(
            STANDARD.decode(image["source"]["data"].as_str().unwrap()).unwrap(),
            signature
        );
        assert!(image.get("text").is_none());
    }
    fs::write(dir.path().join("ordinary.txt"), "ordinary text").unwrap();
    assert!(read_media(dir.path(), &json!({"file_path":"ordinary.txt"}))
        .unwrap()
        .is_none());
}

#[test]
fn attachments_bound_decoded_bytes_count_and_complete_ranges() {
    let small = json!(STANDARD.encode(b"GIF89a"));
    let mut data = b"RIFF1234WEBP".to_vec();
    data.resize(MAX_IMAGE, 0);
    let full = json!(STANDARD.encode(&data));
    let mut images = Attachments::from_encoded(std::slice::from_ref(&full)).unwrap();
    assert!(Attachments::from_encoded(&[full, small.clone()]).is_err());
    assert!(Attachments::from_encoded(&vec![small.clone(); 21]).is_err());
    assert!(Attachments::from_encoded(&[json!("bad!")]).is_err());
    assert!(Attachments::from_encoded(&[json!("AAAA")]).is_err());
    let mut range = Value::Array(Attachments::from_encoded(&[small.clone(), small]).unwrap().blocks);
    assert!(images.collect_read("chatgpt", &mut range).is_err());
    assert_eq!(images.blocks.len(), 1);
    assert_eq!(range.as_array().unwrap().len(), 2);
}

#[test]
fn media_read_rejects_mismatches_oversized_files_and_workspace_escape() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("workspace")).unwrap();
    fs::write(root.join("outside.gif"), b"GIF89a").unwrap();
    let workspace = root.join("workspace");
    fs::write(workspace.join("mismatch.png"), b"GIF89a").unwrap();
    let mut oversized = File::create(workspace.join("oversized.gif")).unwrap();
    oversized.write_all(b"GIF89a").unwrap();
    oversized.set_len(2 * 1024 * 1024 + 1).unwrap();
    drop(oversized);
    assert!(read_media(&workspace, &json!({"file_path":"../outside.gif"})).is_err());
    assert!(read_media(&workspace, &json!({"file_path":"mismatch.png"})).is_err());
    assert!(read_media(&workspace, &json!({"file_path":"oversized.gif"})).is_err());
}

#[test]
fn notebook_reads_paginate_cells_and_outputs_without_raw_write_authority() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("sample.ipynb"),
        br##"{
            "nbformat": 4, "nbformat_minor": 5, "metadata": {"hidden": "metadata-token"},
            "cells": [
                {"cell_type": "markdown", "source": "# Heading", "attachments": {"x": "attachment-token"}},
                {"cell_type": "code", "source": ["a = ", "1\n", "print(a)"], "outputs": [
                    {"output_type":"stream","text":["one","\n"]},
                    {"output_type":"execute_result","data":{"text/plain":["result"],"text/html":"hidden"}},
                    {"output_type":"error","ename":"Error","evalue":"bad","traceback":["line1","line2"]}
                ]}
            ]
        }"##,
    )
    .unwrap();
    let first = read_media(root, &json!({"file_path":"sample.ipynb", "limit":1}))
        .unwrap()
        .unwrap();
    let first_text = first[0]["text"].as_str().unwrap();
    assert!(
        first_text.starts_with("<cell id=\"cell-0\"><cell_type>markdown</cell_type># Heading</cell id=\"cell-0\">\n")
    );
    assert!(first_text.ends_with(TRUNCATED));
    assert!(!first_text.contains("attachment-token"));
    let second = read_media(root, &json!({"file_path":"sample.ipynb", "offset":1}))
        .unwrap()
        .unwrap();
    assert_eq!(
        second,
        json!([{"type":"text", "text":"<cell id=\"cell-1\">a = 1\nprint(a)</cell id=\"cell-1\">\n\none\n\n\nresult\n\nError: bad\nline1\nline2\n"}])
    );
    assert!(run(
        root,
        "Write",
        &json!({"file_path":"sample.ipynb", "content":"replacement"})
    )
    .is_err());
    assert!(read_media(root, &json!({"file_path":"sample.ipynb", "limit":0})).is_err());
    assert!(read_media(root, &json!({"file_path":"sample.ipynb", "offset":2})).is_err());
    let large =
        json!({"outputs":[{"output_type":"stream","text":"x".repeat(10_000)},{"output_type":"stream","text":"y"}]});
    assert_eq!(
        cell_outputs(&large, true).unwrap(),
        ("\n[Outputs are too large to include]".into(), None)
    );
    fs::write(root.join("bad.ipynb"), br#"{"nbformat":4,"cells":{}}"#).unwrap();
    assert!(read_media(root, &json!({"file_path":"bad.ipynb"})).is_err());
}

#[test]
fn edits_are_unique_and_preserve_line_endings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut files = Files::default();
    files
        .run(
            root,
            "Write",
            &json!({"file_path":"a","content":"first\r\nhi\r\nhi\r\n"}),
        )
        .unwrap();
    files.run(root, "Read", &json!({"file_path":"a"})).unwrap();
    assert!(files
        .run(
            root,
            "Edit",
            &json!({"file_path":"a","old_string":"hi","new_string":"bye"})
        )
        .unwrap_err()
        .contains("unique"));
    files
        .run(
            root,
            "Edit",
            &json!({"file_path":"a","old_string":"hi","new_string":"bye","replace_all":true}),
        )
        .unwrap();
    assert_eq!(fs::read(root.join("a")).unwrap(), b"first\r\nbye\r\nbye\r\n");
    assert!(files
        .run(root, "Read", &json!({"file_path":"a","offset":2,"limit":1}))
        .unwrap()
        .starts_with("     2→bye\n"));
}

#[test]
fn read_dedup_requires_covered_content_and_current_bytes() {
    assert_eq!(read_default(Some("42")), 42);
    assert_eq!(read_default(Some("0")), MAX_ROWS);
    assert_eq!(read_default(Some("99999")), MAX_ROWS);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut files = Files::default();
    let path = root.join("a");
    fs::write(&path, "abc\ndef").unwrap();
    let first = json!({"file_path":"a","limit":1});
    let second = json!({"file_path":"a","offset":2});
    assert!(files.run(root, "Read", &first).unwrap().contains("abc"));
    assert_eq!(files.run(root, "Read", &first).unwrap(), UNCHANGED);
    assert!(files.run(root, "Read", &second).unwrap().contains("def"));
    let full = json!({"file_path":"a"});
    assert!(files.run(root, "Read", &full).unwrap().contains("abc"));
    assert_eq!(files.run(root, "Read", &second).unwrap(), UNCHANGED);
    fs::write(&path, "abc\nxyz").unwrap();
    assert!(files.run(root, "Read", &second).unwrap().contains("xyz"));
    fs::write(&path, "z".repeat(MAX_OUTPUT)).unwrap();
    assert!(files.run(root, "Read", &full).is_err());
    assert!(files
        .run(root, "Write", &json!({"file_path":"a","content":"wrong"}))
        .is_err());
}

#[test]
fn text_read_continuation_does_not_skip_or_duplicate_lines() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a"), "first\r\n\r\nthird\r\n").unwrap();
    for offset in [0, 1] {
        let page = run(root, "Read", &json!({"file_path":"a","offset":offset,"limit":2})).unwrap();
        assert!(page.starts_with("     1→first\n     2→\n"));
        assert!(page.contains("lines 1–2 of 3; next offset: 3"));
    }
    assert_eq!(
        run(root, "Read", &json!({"file_path":"a","offset":3})).unwrap(),
        "     3→third"
    );
    assert!(run(root, "Read", &json!({"file_path":"a","offset":4}))
        .unwrap()
        .contains("shorter than"));
}

#[test]
fn text_read_byte_cap_keeps_whole_lines_and_reports_resume_offset() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let long = "é".repeat(20_000);
    fs::write(root.join("a"), format!("{long}\n{long}\nend")).unwrap();
    let page = run(root, "Read", &json!({"file_path":"a"})).unwrap();
    assert!(page.len() <= MAX_OUTPUT);
    assert_eq!(page.lines().next().unwrap(), format!("     1→{long}"));
    assert!(page.contains("byte limit reached: showing lines 1–1 of 3; next offset: 2"));
    let next = run(root, "Read", &json!({"file_path":"a","offset":2})).unwrap();
    assert_eq!(next, format!("     2→{long}\n     3→end"));
}

#[test]
fn guidance_reads_preserve_raw_text_without_granting_edit_authority() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let original = "# Heading\r\n\r\n  indented\r\n";
    fs::write(root.join("CLAUDE.md"), original).unwrap();
    assert_eq!(read_raw_text(root, Path::new("CLAUDE.md")).unwrap(), original);
    assert!(read_raw_text(root, Path::new("../CLAUDE.md")).is_err());
    assert!(run(
        root,
        "Edit",
        &json!({"file_path":"CLAUDE.md","old_string":"Heading","new_string":"Changed"})
    )
    .is_err());
    assert_eq!(fs::read_to_string(root.join("CLAUDE.md")).unwrap(), original);
}

#[test]
fn mutation_requires_fresh_read_and_new_write_cannot_clobber() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("a");
    let read = json!({"file_path":"a"});
    let write = json!({"file_path":"a","content":"new"});
    let edit = json!({"file_path":"a","old_string":"was","new_string":"new"});
    let mut files = Files::default();
    fs::write(&path, "was").unwrap();
    assert!(files.run(root, "Write", &write).is_err());
    assert!(files.run(root, "Edit", &edit).is_err());
    files.run(root, "Read", &read).unwrap();
    fs::write(&path, "was changed").unwrap();
    assert!(files.run(root, "Write", &write).is_err());
    assert!(files.run(root, "Edit", &edit).is_err());
    let workspace = Workspace {
        supplied: root,
        canonical: fs::canonicalize(root).unwrap(),
    };
    let canonical_path = workspace.resolve(Path::new("a"), false).unwrap();
    let cancel = AtomicBool::new(false);
    assert!(replace(&workspace, &canonical_path, "new", None, &cancel).is_err());
    assert!(replace(&workspace, &canonical_path, "new", Some(b"was"), &cancel).is_err());
    cancel.store(true, Ordering::Release);
    assert_eq!(
        replace(&workspace, &canonical_path, "new", Some(b"was changed"), &cancel).unwrap_err(),
        "Cancelled"
    );
    assert_eq!(repo_walk(root, &cancel).unwrap_err(), "Cancelled");
    assert_eq!(
        search(&workspace, "Grep", &json!({"pattern":"was"}), &cancel).unwrap_err(),
        "Cancelled"
    );
    assert_eq!(
        grep::matching_lines("was", &regex::bytes::Regex::new("was").unwrap(), false, false, &cancel).unwrap_err(),
        "Cancelled"
    );
    assert_eq!(fs::read(&path).unwrap(), b"was changed");
    files.run(root, "Read", &read).unwrap();
    files.run(root, "Write", &write).unwrap();
    assert!(files.run(root, "Write", &write).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"new");
}

#[test]
fn grep_pages_context_separators_and_ignores_synthetic_eof() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = root.join("a.txt");
    fs::write(&a, "hit\na\nb\nc\nhit\n").unwrap();
    let grep = |input: Value| run(root, "Grep", &input).unwrap();
    assert_eq!(
        grep(json!({"pattern":"hit","output_mode":"content","context":1,"offset":2,"head_limit":2})),
        "--\na.txt-4-c\n\n[Showing results with pagination = limit: 2, offset: 2]"
    );
    fs::write(root.join("b.txt"), "hit\n").unwrap();
    for middle in ["a\n", "a\nb\n"] {
        fs::write(&a, format!("hit\n{middle}hit\n")).unwrap();
        let output = grep(json!({"pattern":"hit","output_mode":"content","context":1}));
        assert_eq!(output.matches("\n--\n").count(), 1);
        assert!(output.ends_with("\n--\nb.txt:1:hit"));
    }
    let search =
        |pattern: &str, mode: &str| grep(json!({"pattern":pattern,"path":"a.txt","multiline":true,"output_mode":mode}));
    fs::write(&a, "").unwrap();
    for pattern in ["^$", "(?s).*?"] {
        assert_eq!(search(pattern, "files_with_matches"), "No files found");
        assert_eq!(search(pattern, "content"), "No matches found");
        assert!(search(pattern, "count").starts_with("No matches found"));
    }
    for (text, n) in [("a\nb\n", 4), ("a\nb", 3)] {
        fs::write(&a, text).unwrap();
        assert!(search("(?s).*?", "count").starts_with(&format!("a.txt:{n}\n")));
        assert_eq!(search("^$", "files_with_matches"), "No files found");
        assert_eq!(search("b$", "content"), "a.txt:2:b");
    }
    fs::write(&a, "a\n\n").unwrap();
    assert_eq!(search("^$", "content"), "a.txt:2:");
}

#[test]
fn grep_multiline_matches_rg16_in_all_modes() {
    // rg 16.0.0 -U --multiline-dotall (-c, -n, -l). Each cell is count:line_numbers;
    // -l agreed with the presence of a nonzero count for every file.
    let texts = [
        "",
        "abc",
        "abc\n",
        "a\nb",
        "a\nb\n",
        "\n",
        "a\n\n",
        "a\ngap\nb",
        "a\ngap\nb\n",
        "é",
    ];
    let dir = tempfile::tempdir().unwrap();
    for (i, text) in texts.iter().enumerate() {
        fs::write(dir.path().join(format!("{i}.txt")), text).unwrap();
    }
    for (pattern, cells) in [
        (r"\n?\z", "0: 1:1 1:1 1:2 1:2 1:1 1:2 1:3 1:3 1:1"),
        (r"\s*$", "0: 1:1 1:1 1:12 2:12 1:1 1:12 2:123 3:123 1:1"),
        (r"(\n\n)?\z", "0: 1:1 0: 1:2 0: 0: 1:12 1:3 0: 1:1"),
        (r"(?s).*?", "0: 3:1 4:1 3:12 4:12 1:1 3:12 7:123 8:123 2:1"),
        (r"^$", "0: 0: 0: 0: 0: 1:1 1:2 0: 0: 0:"),
        (r"b$", "0: 0: 0: 1:2 1:2 0: 0: 1:3 1:3 0:"),
        (r"a|\n?\z", "0: 1:1 2:1 1:12 2:12 1:1 2:12 2:123 3:123 1:1"),
        (r"a\n|\n?\z", "0: 1:1 1:1 1:12 2:12 1:1 2:12 2:13 2:13 1:1"),
        (r"\z", "0: 1:1 0: 1:2 0: 0: 0: 1:3 0: 1:1"),
        (r"^a|\n?\z", "0: 1:1 2:1 1:12 2:12 1:1 2:12 2:13 2:13 1:1"),
        (r"\n?", "0: 3:1 4:1 2:12 3:12 1:1 3:12 5:123 6:123 2:1"),
        (r"\n|b", "0: 1:1 2:1 2:12 3:12 1:1 2:12 3:123 4:123 0:"),
        (r"a.*?b", "0: 1:1 1:1 1:12 1:12 0: 0: 1:123 1:123 0:"),
    ] {
        let mut names = Vec::new();
        let mut counts = Vec::new();
        let mut rows = Vec::new();
        let mut total = 0;
        assert_eq!(cells.split_whitespace().count(), texts.len());
        for (i, cell) in cells.split_whitespace().enumerate() {
            let (count, lines) = cell.split_once(':').unwrap();
            if count == "0" {
                continue;
            }
            names.push(format!("{i}.txt"));
            counts.push(format!("{i}.txt:{count}"));
            total += count.parse::<usize>().unwrap();
            for n in lines.bytes().map(|b| usize::from(b - b'0')) {
                let line = texts[i].lines().nth(n - 1).unwrap();
                rows.push(format!("{i}.txt:{n}:{line}"));
            }
        }
        let files = names.len();
        let grep = |mode: &str| {
            run(
                dir.path(),
                "Grep",
                &json!({"pattern":pattern,"multiline":true,"output_mode":mode}),
            )
            .unwrap()
        };
        assert_eq!(
            grep("files_with_matches"),
            format!("Found {files} files\n{}", names.join("\n")),
            "{pattern}"
        );
        assert_eq!(grep("content"), rows.join("\n"), "{pattern}");
        assert_eq!(
            grep("count"),
            format!(
                "{}\n\nFound {total} total occurrences across {files} files.",
                counts.join("\n")
            ),
            "{pattern}"
        );
    }
}

#[test]
fn grep_totals_follow_the_visible_page_not_the_entire_scan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("a.txt"), "hit hit\nend\nhit\nend\n").unwrap();
    fs::write(root.join("b.txt"), "hit\n").unwrap();
    let grep = |input: Value| run(root, "Grep", &input).unwrap();
    assert_eq!(
        grep(json!({"pattern":"hit","path":"a.txt","output_mode":"count"})),
        "a.txt:2\n\nFound 2 total occurrences across 1 file."
    );
    assert_eq!(
        grep(json!({"pattern":"hit","output_mode":"count","head_limit":0})),
        "a.txt:2\nb.txt:1\n\nFound 3 total occurrences across 2 files."
    );
    assert_eq!(
        grep(json!({"pattern":"hit","output_mode":"count","offset":1,"head_limit":1})),
        "b.txt:1\n\nFound 1 total occurrence across 1 file. with pagination = offset: 1"
    );
    assert_eq!(
        grep(json!({"pattern":"hit","output_mode":"count","offset":2})),
        "No matches found\n\nFound 0 total occurrences across 0 files. with pagination = offset: 2"
    );
    assert_eq!(
        grep(json!({"pattern":"hit","head_limit":1})),
        "Found 1 file limit: 1\na.txt"
    );
    assert_eq!(grep(json!({"pattern":"absent"})), "No files found");
    for (pattern, count) in [("hit", 2), ("hit.*?end", 2), ("hit.*?", 3)] {
        let result = grep(json!({"path":"a.txt","pattern":pattern,"output_mode":"count","multiline":true}));
        assert!(result.starts_with(&format!("a.txt:{count}\n")), "{result}");
    }
    fs::write(root.join("large.txt"), "x".repeat(MAX_FILE + 1)).unwrap();
    let partial = grep(json!({"pattern":"hit","output_mode":"count"}));
    assert!(partial.ends_with(TRUNCATED) && partial.contains("Found 3 total occurrences"));
    fs::write(
        root.join("large.txt"),
        format!("{}\n{}\nhit", "x".repeat(501), "hit".repeat(170)),
    )
    .unwrap();
    let long = grep(json!({"pattern":"hit","path":"large.txt","output_mode":"content","-B":1}));
    assert_eq!(
        long,
        "large.txt-1-[Omitted long context line]\nlarge.txt:2:[Omitted long matching line]\nlarge.txt:3:hit"
    );
    fs::write(root.join("large.txt"), "hit\n".repeat(32_000)).unwrap();
    let bounded = grep(json!({"pattern":"hit","path":"large.txt","output_mode":"content","head_limit":0}));
    assert!(bounded.len() <= MAX_OUTPUT && bounded.ends_with(TRUNCATED));
}

#[test]
fn grep_pages_context_after_filtering_and_multiline_matching() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["a.rs", "b.rs", "a.py"] {
        fs::write(root.join(name), "before\r\nstart\r\nend\r\nafter\r\nextra").unwrap();
    }
    let mut input = json!({"pattern":"start.*end","multiline":true,"type":"rust","glob":"*.rs,*.py !b.rs","context":1,"-C":2,"output_mode":"content"});
    assert_eq!(
        run(root, "Grep", &input).unwrap(),
        "a.rs-1-before\na.rs:2:start\na.rs:3:end\na.rs-4-after"
    );
    input["offset"] = json!(1);
    input["head_limit"] = json!(2);
    assert_eq!(
        run(root, "Grep", &input).unwrap(),
        "a.rs:2:start\na.rs:3:end\n\n[Showing results with pagination = limit: 2, offset: 1]"
    );
    input["multiline"] = json!(false);
    assert_eq!(
        run(root, "Grep", &input).unwrap(),
        "No matches found\n\n[Showing results with pagination = offset: 1]"
    );
    let tools = crate::codex_schema::tools(&schemas(true));
    let spec = &tools.iter().find(|t| t["name"] == "Grep").unwrap()["parameters"]["properties"];
    assert_eq!(spec["pattern"]["type"], "string");
    assert_eq!(spec["context"]["type"], json!(["integer", "null"]));
    assert!(spec["output_mode"]["enum"].as_array().unwrap().contains(&Value::Null));
}

#[test]
fn edit_creation_cannot_clobber_or_use_an_out_of_range_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut files = Files::default();
    let input = json!({"file_path":"a","old_string":"","new_string":"one"});
    files.run(dir.path(), "Edit", &input).unwrap();
    files
        .run(dir.path(), "Read", &json!({"file_path":"a","offset":2}))
        .unwrap();
    assert!(files
        .run(dir.path(), "Write", &json!({"file_path":"a","content":"two"}))
        .is_err());
    files.run(dir.path(), "Read", &json!({"file_path":"a"})).unwrap();
    assert!(files.run(dir.path(), "Edit", &input).is_err());
    assert_eq!(fs::read(dir.path().join("a")).unwrap(), b"one");
}

#[test]
fn rejects_escape_and_supports_glob_and_grep() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("nested")).unwrap();
    fs::write(root.join("nested/a.txt"), "No\nYES\n").unwrap();
    assert!(run(root, "Write", &json!({"file_path":"../escape","content":"no"})).is_err());
    assert!(run(root, "Glob", &json!({"pattern":"**/*.txt"}))
        .unwrap()
        .contains("a.txt"));
    assert!(run(
        root,
        "Grep",
        &json!({"pattern":"yes","glob":"*.txt","-i":true,"output_mode":"content"})
    )
    .unwrap()
    .contains("a.txt:2:YES"));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_for_read_write_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    assert!(run(dir.path(), "Read", &json!({"file_path":"link/secret.txt"})).is_err());
    assert!(run(dir.path(), "Write", &json!({"file_path":"link/new","content":"no"})).is_err());
    assert!(!run(dir.path(), "Glob", &json!({"pattern":"**/*.txt"}))
        .unwrap()
        .contains("secret"));
}
