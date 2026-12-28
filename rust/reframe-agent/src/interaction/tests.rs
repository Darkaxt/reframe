use super::*;

struct Interview {
    shown: usize,
    answer: String,
}
impl Ui for Interview {
    fn delta(&mut self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn approve(&mut self, _: &str, _: &Value) -> bool {
        panic!("unexpected permission prompt")
    }
    fn interview(&mut self, _: Value) -> Result<Value, String> {
        self.shown += 1;
        Ok(json!([{"selected":[],"other":self.answer}]))
    }
    fn plan_review(&mut self, view: Value) -> Result<Value, String> {
        assert_eq!(view["action"], "review");
        assert_eq!(view["plan"], "");
        self.shown += 1;
        match self.shown {
            1 => Ok(json!({"outcome":"invalidate"})),
            2 => Ok(json!({"outcome":"leave"})),
            _ => panic!("unexpected third view"),
        }
    }
}
fn session(root: &Path) -> Session {
    let path = root.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
    Session::open(
        root,
        &path,
        false,
        Provider::new("chatgpt", "codexplan", None).unwrap(),
        Arc::default(),
    )
    .unwrap()
}
#[test]
fn empty_review_discard_redisplays_instead_of_denying() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = session(dir.path());
    s.history.plan.transition(true);
    let mut ui = Interview {
        shown: 0,
        answer: String::new(),
    };
    s.call("ExitPlanMode", &json!({}), "exit", &mut ui, false).unwrap();
    assert_eq!(ui.shown, 2);
    assert!(!s.history.plan.active && s.leave_turn);
}
#[test]
fn accepted_cjk_answer_survives_batch_and_post_hook() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut s = session(root);
    let hook = json!({"hooks":{"PostToolUse":[{"matcher":"AskUserQuestion","hooks":[{"type":"command","command":"cat > observed.json"}]}]}});
    s.extensions = process::Extensions::open(root, &hook, &s.cancel).unwrap();
    let mut ui = Interview {
        shown: 0,
        answer: "漢".repeat(90000),
    };
    let input = json!({"questions":[{"header":"Choice","question":"Which?","options":[{"label":"A","description":"First"},{"label":"B","description":"Second"}]}]});
    let mut calls = vec![json!({"type":"tool_use","name":"AskUserQuestion","input":input,"id":"ask"})];
    calls.extend((0..12).map(|i| json!({"type":"tool_use","name":"LSP","input":{},"id":format!("lsp{i}")})));
    let result = s
        .results(
            &json!({"content":calls}),
            &[json!({"name":"AskUserQuestion"})],
            &mut ui,
            false,
        )
        .unwrap();
    assert_eq!(ui.shown, 1);
    let row = &result["content"][0];
    assert_eq!(row["is_error"], false, "{row}");
    assert!(row["content"].as_str().unwrap().contains(&ui.answer));
    assert_eq!(result["content"][12]["is_error"], true);
    let observed: Value = serde_json::from_slice(&std::fs::read(root.join("observed.json")).unwrap()).unwrap();
    assert_eq!(observed["interaction"]["answers"]["Which?"], ui.answer);
    assert_eq!(observed["tool_response"], row["content"]);
}
