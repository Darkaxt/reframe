//! Synthetic responses for the separate CI interview fixture. No configurable commands or network.
use super::{QueryError, Ui};
use serde_json::{json, Value};

pub(super) fn answer(request: Value, ui: &mut dyn Ui) -> Result<Value, QueryError> {
    let last = request["messages"]
        .as_array()
        .and_then(|m| m.last())
        .ok_or_else(|| "No prompt".to_string())?;
    if let Some(message) = crate::resource_fixture::reply(last) {
        if let Some(text) = message["content"][0]["text"].as_str() {
            ui.delta(text)?;
        }
        return Ok(message);
    }
    let (name, input) = match last["content"].as_str() {
        Some("fixture skip") => (
            "AskUserQuestion",
            json!({"questions":[{"header":"Details","question":"Any details?","kind":"text"}]}),
        ),
        Some("fixture questions") => (
            "AskUserQuestion",
            json!({"questions":[
                {"header":"Approach","question":"Which approach?","multiSelect":false,"options":[
                    {"label":"Small (Recommended)","description":"Focused","preview":"```rust\nfn check() {}\n```"},
                    {"label":"Large","description":"Broader","preview":"**More**"}]},
                {"header":"Scope","question":"Which targets?","multiSelect":true,"options":[
                    {"label":"CLI","description":"Terminal"},{"label":"WPF","description":"Window"}]}
            ]}),
        ),
        Some("fixture review" | "fixture dispute" | "fixture cancel") => ("ExitPlanMode", json!({})),
        _ => {
            ui.delta("Offline fixture ended")?;
            return Ok(
                json!({"role":"assistant","content":[{"type":"text","text":"Offline fixture ended"}],"stop_reason":"end_turn"}),
            );
        }
    };
    Ok(
        json!({"role":"assistant","content":[{"type":"tool_use","id":uuid::Uuid::new_v4().to_string(),"name":name,"input":input}],"stop_reason":"tool_use"}),
    )
}

pub(super) fn allowance() -> Value {
    let window = json!({"used_percent":10,"reset_at":4102444800u64});
    json!({"plan_type":"plus","credits":{"has_credits":false,"unlimited":false,"balance":"0"},"rate_limit":{"primary_window":window,"secondary_window":window}})
}

pub(super) fn review(request: Value) -> Result<Value, String> {
    let packet: Value = serde_json::from_str(request["messages"][0]["content"].as_str().ok_or("Missing packet")?)
        .map_err(|e| e.to_string())?;
    if request.get("tools").is_some() || packet["binding"]["model"] != request["model"] {
        return Err("Wrong recipient or tool access".into());
    }
    let report = if packet["binding"]["role"] == "author" {
        if packet["task"] == "fixture dispute" {
            json!({"disputed":true,"changes":"Fixture disagreement"})
        } else {
            json!({"disputed":false,"plan":"Revised fixture plan\nVerify both clients.\n","changes":"Added verification"})
        }
    } else if packet["plan"]
        .as_str()
        .is_some_and(|s| s.starts_with("Revised fixture plan"))
    {
        json!({"status":"reviewed","findings":[]})
    } else {
        json!({"status":"changes requested","findings":[{"anchor":"criteria.md:1","severity":"important","problem":"Missing verification","fix":"Verify both clients"}]})
    };
    Ok(json!({"stop_reason":"end_turn","content":[{"type":"text","text":report.to_string()}]}))
}
