use super::*;

fn choice_question() -> Value {
    json!({
        "question": "Which?",
        "header": "Choice",
        "options": [
            {"label": "A", "description": "First", "preview": "example"},
            {"label": "B", "description": "Second"}
        ]
    })
}

fn plain_choice_question() -> Value {
    json!({
        "question": "Color?",
        "header": "Color",
        "options": [
            {"label": "Red", "description": "Warm"},
            {"label": "Blue", "description": "Cool"}
        ]
    })
}

fn assert_strict_schema_recursive(node: &Value) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if obj.get("type").and_then(Value::as_str) == Some("object") {
        assert_eq!(obj.get("additionalProperties"), Some(&json!(false)));
        let props = obj
            .get("properties")
            .and_then(Value::as_object)
            .expect("object must have properties");
        assert!(!props.is_empty(), "no empty dynamic objects");
        let req = obj
            .get("required")
            .and_then(Value::as_array)
            .expect("object must have required");
        assert_eq!(req.len(), props.len());
        for key in props.keys() {
            assert!(req.iter().any(|v| v.as_str() == Some(key.as_str())));
        }
        for child in props.values() {
            assert_strict_schema_recursive(child);
        }
    }
    if let Some(items) = obj.get("items") {
        assert_strict_schema_recursive(items);
    }
    for comb in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = obj.get(comb).and_then(Value::as_array) {
            for branch in branches {
                assert_strict_schema_recursive(branch);
            }
        }
    }
}

#[test]
fn strict_codex_schema_transform_is_valid_with_nullable_fields() {
    for fmt in [None, Some(PreviewFormat::Markdown), Some(PreviewFormat::Html)] {
        let tool = schema_with_preview(fmt);
        let transformed = crate::codex_schema::tools(&[tool]);
        assert_eq!(transformed.len(), 1);
        let params = &transformed[0]["parameters"];
        assert_eq!(transformed[0]["strict"], json!(true));
        assert_strict_schema_recursive(params);
        assert!(params["properties"].get("answers").is_none());
        assert!(params["properties"].get("annotations").is_none());
        let meta_branches = params["properties"]["metadata"]["anyOf"].as_array().unwrap();
        assert_eq!(meta_branches[0]["additionalProperties"], json!(false));
        assert_eq!(meta_branches[0]["required"], json!(["source"]));
        let q_props = &params["properties"]["questions"]["items"]["properties"];
        let opt_branches = q_props["options"]["anyOf"].as_array().unwrap();
        assert_eq!(opt_branches[0]["items"]["additionalProperties"], json!(false));
    }
    assert!(schema_with_preview(None)["description"]
        .as_str()
        .unwrap()
        .find("option.preview")
        .is_none());
    assert!(schema_with_preview(Some(PreviewFormat::Html))["description"]
        .as_str()
        .unwrap()
        .contains("HTML fragment"));
}

#[test]
fn validate_rejects_model_answers_bounds_control_and_bidi_chars() {
    let mut input = json!({"questions": [choice_question()]});
    assert!(validate(&input).is_ok());

    input["metadata"] = json!({"source": "remember"});
    assert!(validate(&input).is_ok());

    let mut forged = input.clone();
    forged["answers"] = json!({"Which?": "A"});
    assert!(validate(&forged).is_err());

    let mut forged_ann = input.clone();
    forged_ann["annotations"] = json!({"Which?": {"notes": "hi"}});
    assert!(validate(&forged_ann).is_err());

    let mut oversize = json!({"questions": [choice_question()]});
    oversize["questions"][0]["options"][0]["description"] = Value::String("x".repeat(33 * 1024));
    assert!(validate(&oversize).is_err());

    let mut bidi = json!({"questions": [choice_question()]});
    bidi["questions"][0]["question"] = json!("Safe?\u{202E}evil");
    assert!(validate(&bidi).is_err());

    let mut ctrl = json!({"questions": [choice_question()]});
    ctrl["questions"][0]["header"] = json!("Bad\u{0007}");
    assert!(validate(&ctrl).is_err());

    let single_opt = json!({
        "questions": [{
            "question": "Only one?",
            "header": "One",
            "options": [{"label": "A", "description": "Only"}]
        }]
    });
    assert!(validate(&single_opt).unwrap_err().contains("not shown"));
}

#[test]
fn validate_html_preview_checks_fragments_and_blocks_unsafe_tags() {
    let make = |p: &str| {
        json!({
            "questions": [{
                "question": "Layout?",
                "header": "Layout",
                "options": [
                    {"label": "Card", "description": "Card layout", "preview": p},
                    {"label": "List", "description": "List layout"}
                ]
            }]
        })
    };
    assert!(validate_with_preview(&make("<div>Hello</div>"), Some(PreviewFormat::Html)).is_ok());
    for bad in [
        "<html><body>hi</body></html>",
        "<!DOCTYPE html><div>x</div>",
        "<div><script>alert(1)</script></div>",
        "<div><style>body{}</style></div>",
        "plain text without tags",
    ] {
        let err = validate_with_preview(&make(bad), Some(PreviewFormat::Html)).unwrap_err();
        assert!(err.contains("Card") && err.contains("Layout?"));
    }
}

#[test]
fn validate_text_and_number_questions_and_reply_boundaries() {
    let input = json!({
        "questions": [
            {"question": "Name?", "header": "Name", "kind": "text", "options": null},
            {
                "question": "Threads?",
                "header": "Count",
                "kind": "number",
                "min": 0.0,
                "max": 1.0,
                "step": 0.1,
                "defaultValue": 0.3,
                "unit": "sec"
            }
        ]
    });
    let qs = validate(&input).unwrap();

    let bad_num_opts = json!({
        "questions": [{"question": "N?", "header": "N", "kind": "number", "min": 1, "max": 2, "options": []}]
    });
    assert!(validate(&bad_num_opts).is_err());

    let bad_step_default = json!({
        "questions": [{"question": "N?", "header": "N", "kind": "number", "min": 0, "max": 10, "step": 2, "defaultValue": 3}]
    });
    assert!(validate(&bad_step_default).is_err());

    // No implied default for blank number value; out-of-range and off-step rejected.
    for bad_val in ["", "   ", "1.1", "-0.1", "0.25", "NaN", "inf"] {
        assert!(answer(qs, json!([{"value": "ok"}, {"value": bad_val}]), false).is_err());
    }

    let ok = answer(
        qs,
        json!([{"value": "Alice"}, {"value": "0.3", "images": ["YWJj"]}]),
        false,
    )
    .unwrap();
    assert_eq!(ok["outcome"], json!("submit"));
    assert_eq!(ok["answers"]["Name?"], json!("Alice"));
    assert_eq!(ok["answers"]["Threads?"], json!("0.3 sec"));
    assert_eq!(ok["images"], json!(["YWJj"]));
    assert!(ok["text"].as_str().unwrap().contains("[image #1]"));

    // Regression: large min must not loosen step tolerance or accept nonfinite ratios.
    let large_min = json!({
        "questions": [{
            "question": "Offset?",
            "header": "Offset",
            "kind": "number",
            "min": 1e9,
            "max": 1e9 + 10.0,
            "step": 1.0
        }]
    });
    let lqs = validate(&large_min).unwrap();
    assert!(answer(lqs, json!([{"value": "1000000000.5"}]), false).is_err());
    assert!(answer(lqs, json!([{"value": "1000000001"}]), false).is_ok());

    let huge_span = json!({
        "questions": [{
            "question": "Huge?",
            "header": "Huge",
            "kind": "number",
            "min": -1e308,
            "max": 1e308,
            "step": 1.0
        }]
    });
    let hqs = validate(&huge_span).unwrap();
    assert!(answer(hqs, json!([{"value": "1e308"}]), false).is_err());
}

#[test]
fn result_limit_counts_utf16_units_of_the_finished_text() {
    let input = json!({"questions": [{"question": "Name?", "header": "Name", "kind": "text"}]});
    let qs = validate(&input).unwrap();
    let check = |value: String| {
        let reply = json!([{ "value": value }]);
        let checked = check_reply(qs, &reply, false);
        assert_eq!(checked, answer(qs, reply, false).map(drop));
        checked
    };
    let frame =
        "User has answered your questions: \"Name?\"=\"\". You can now continue with the user's answers in mind.";
    let room = 100_000 - frame.len();
    for (unit, width) in [("x", 1), ("\u{6F22}", 1), ("\u{1F600}", 2), ("\"", 2)] {
        let fits = unit.repeat(room / width);
        assert!(check(fits.clone()).is_ok(), "{unit}");
        assert!(check(fits + &unit.repeat(2)).unwrap_err().contains("100000 characters"));
    }
    assert!(check("x".repeat(room + 1)).unwrap_err().contains("100001 of 100000"));
}

#[test]
fn answer_enforces_outcomes_unanswered_rows_derived_preview_and_images() {
    let mut input = json!({"questions": [choice_question()]});
    let qs = validate(&input).unwrap();

    // Retained regressions: null decline, empty/out-of-bounds/duplicate/extra selections, blank Other.
    for invalid in [
        json!(null),
        json!([]),
        json!([{"selected": [2]}]),
        json!([{"selected": [0, 1]}]),
        json!([{"selected": [0, 0]}]),
        json!([{"selected": [0], "other": "extra"}]),
        json!([{"selected": [], "other": "   "}]),
        json!([{"selected": [0], "preview": "forged"}]),
        json!([{"selected": [], "notes": "just a note"}]),
    ] {
        assert!(answer(qs, invalid, true).is_err());
    }

    // Q4: Preview single-select requires choosing an actual option, not Other or image-only Other.
    assert!(answer(qs, json!([{"selected": [], "other": "custom"}]), false).is_err());
    assert!(answer(qs, json!([{"selected": [], "images": ["aW1nMQ=="]}]), false).is_err());

    // Finish only allowed while planning.
    assert!(answer(qs, json!({"outcome": "finish", "rows": [null]}), false).is_err());
    let fin = answer(qs, json!({"outcome": "finish", "rows": [null]}), true).unwrap();
    assert_eq!(fin["outcome"], json!("finish"));
    assert!(fin["text"].as_str().unwrap().contains("(unanswered)"));

    // Derived preview + notes.
    let sub = answer(qs, json!([{"selected": [0], "notes": "please"}]), false).unwrap();
    assert_eq!(sub["annotations"]["Which?"]["preview"], json!("example"));
    assert_eq!(sub["annotations"]["Which?"]["notes"], json!("please"));
    assert!(sub["text"]
        .as_str()
        .unwrap()
        .contains("selected preview:\nexample user notes: please"));

    // Q6: Image-only Other on non-preview choice question + chat outcome; blank Other rejected.
    let plain_input = json!({"questions": [plain_choice_question()]});
    let plain_qs = validate(&plain_input).unwrap();
    assert!(answer(plain_qs, json!([{"selected": [], "other": "  "}]), false).is_err());
    let img_only = answer(
        plain_qs,
        json!({"outcome": "chat", "rows": [{"selected": [], "images": ["aW1nMQ=="]}]}),
        false,
    )
    .unwrap();
    assert_eq!(img_only["outcome"], json!("chat"));
    assert_eq!(img_only["answers"]["Color?"], json!("[Other: attached image]"));
    assert_eq!(img_only["images"], json!(["aW1nMQ=="]));
    assert!(img_only["text"].as_str().unwrap().contains("[image #1]"));

    // Multi-select + Other + more outcome.
    input["questions"][0]["multiSelect"] = json!(true);
    let qs_multi = validate(&input).unwrap();
    let more = answer(
        qs_multi,
        json!({"outcome": "more", "rows": [{"selected": [1], "other": "C"}]}),
        false,
    )
    .unwrap();
    assert_eq!(more["outcome"], json!("more"));
    assert_eq!(more["answers"]["Which?"], json!("B, C"));
    assert!(more["annotations"].as_object().unwrap().is_empty());
}
