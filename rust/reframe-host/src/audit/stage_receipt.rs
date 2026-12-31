//! Checkout-bound audit facts. The audit tool's dispatch and status are not changed by these lookups.

use std::path::Path;

use serde_json::Value;

use super::{field, ledger_entries, SEATS};

pub(super) fn seat_at_recording(
    roster: &[Value],
    ledger: &[Value],
    request_id: &str,
    giver: &Value,
) -> Option<&'static str> {
    let request = ledger
        .iter()
        .find(|entry| entry["kind"] == "request" && entry["id"] == request_id)?;
    let seat = SEATS.iter().find(|seat| seat.provider == field(giver, "provider"))?;
    let (manager, id) = (field(request, "manager"), field(giver, "id"));
    if manager.is_empty() || id.is_empty() {
        return None;
    }
    let manager_thread = roster.iter().find(|thread| thread["id"] == manager);
    let names = [
        manager_thread.map_or("", |thread| field(thread, "name")),
        field(request, "managerName"),
        field(request, "project"),
    ];
    let persistent = names
        .iter()
        .filter(|name| !name.is_empty())
        .find_map(|name| {
            let wanted = name_key(name) + "auditor";
            roster.iter().find(|thread| {
                thread["provider"] == seat.provider
                    && thread["named"] != false
                    && thread["id"] != manager
                    && name_key(field(thread, "name")) == wanted
                    && (field(thread, "openedBy").is_empty()
                        || thread.get("parent").unwrap_or(&thread["openedBy"]).as_str() == Some(manager))
            })
        })
        .is_some_and(|thread| thread["id"] == id);
    (persistent || request["auditorId"] == id).then_some(seat.label)
}

fn name_key(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect()
}

fn alternate_seat(request: &Value, verdict: &Value) -> bool {
    let provider = field(verdict, "auditorProvider");
    if provider == field(request, "provider") || !SEATS.iter().any(|seat| request["provider"] == seat.provider) {
        return false;
    }
    let Some(seat) = SEATS.iter().find(|seat| seat.provider == provider) else {
        return false;
    };
    match verdict.get("seat") {
        Some(recorded) => recorded == seat.label,
        // Pre-seat receipts can identify the other persistent auditor only by its recorded provenance.
        None => {
            let manager = field(request, "manager");
            !manager.is_empty()
                && verdict["auditorOpenedBy"] == manager
                && ["managerName", "project"].iter().any(|key| {
                    let name = field(request, key);
                    !name.is_empty() && name_key(field(verdict, "auditorName")) == name_key(name) + "auditor"
                })
        }
    }
}

fn answer<'a>(entries: &'a [Value], request: &Value) -> Option<&'a Value> {
    let id = field(request, "id");
    if id.is_empty() {
        return None;
    }
    let mut verdicts = entries.iter().filter(|entry| {
        let head = field(entry, "head");
        entry["kind"] == "verdict"
            && entry["request"] == id
            && !field(entry, "auditor").is_empty()
            && matches!(field(entry, "verdict"), "AUTHORIZE" | "BLOCK")
            && (7..=40).contains(&head.len())
            && head.bytes().all(|byte| byte.is_ascii_hexdigit())
            && entry["at"].as_i64().is_some()
    });
    let auditor = match field(request, "decision") {
        "wake" => field(request, "auditorId"),
        "launch" => {
            let manager = field(request, "manager");
            let seat = SEATS.iter().find(|seat| request["provider"] == seat.provider)?;
            verdicts
                .clone()
                .find(|verdict| {
                    !manager.is_empty()
                        && verdict["auditorOpenedBy"] == manager
                        && verdict["auditorProvider"] == seat.provider
                        && verdict.get("seat").is_none_or(|recorded| recorded == seat.label)
                })
                .map_or("", |verdict| field(verdict, "auditor"))
        }
        _ => return None,
    };
    verdicts.rfind(|verdict| {
        let addressed = !auditor.is_empty() && verdict["auditor"] == auditor;
        let matching_seat = verdict.get("seat").is_none_or(|recorded| {
            SEATS.iter().any(|seat| {
                request["provider"] == seat.provider
                    && verdict["auditorProvider"] == seat.provider
                    && recorded == seat.label
            })
        });
        (addressed && matching_seat) || alternate_seat(request, verdict)
    })
}

/// The latest verified verdict for a request explicitly bound to this checkout.
pub(crate) fn stage_verdict(profile: &Path, checkout: &Path) -> Option<String> {
    let normalized = |path: &str| path.trim_end_matches(['/', '\\']).replace('\\', "/").to_lowercase();
    let folder = normalized(checkout.to_str()?);
    if folder.is_empty() {
        return None;
    }
    use reframe_stage::checkout::Location;

    let entries = ledger_entries(profile);
    let bound_requests = entries
        .iter()
        .filter(|entry| entry["kind"] == "request" && normalized(field(entry, "checkout")) == folder);
    let mut candidates = bound_requests
        .filter_map(|request| {
            let identity = serde_json::from_value::<Location>(request.get("checkout_location")?.clone()).ok()?;
            Some((request, identity))
        })
        .peekable();
    candidates.peek()?;
    let location = Location::observe(checkout)?;
    candidates
        .filter(|(_, observed)| *observed == location)
        .filter_map(|(request, _)| answer(&entries, request))
        .max_by_key(|verdict| verdict["at"].as_i64().unwrap_or(0))
        .map(|verdict| format!("{} at {}", field(verdict, "verdict"), field(verdict, "head")))
}
