use super::*;
use serde_json::json;

#[test]
fn parse_hours_validates_range_and_default() {
    assert_eq!(parse_hours(&json!({})).unwrap(), 24);
    assert_eq!(parse_hours(&json!({ "hours": null })).unwrap(), 24);
    assert_eq!(parse_hours(&json!({ "hours": 1 })).unwrap(), 1);
    assert_eq!(parse_hours(&json!({ "hours": 840 })).unwrap(), 840);
    assert!(parse_hours(&json!({ "hours": 0 })).is_err());
    assert!(parse_hours(&json!({ "hours": 841 })).is_err());
    assert!(parse_hours(&json!({ "hours": "24" })).is_err());
}

#[test]
fn load_threads_maps_conversation_ids_and_detects_wsl() {
    let dir = std::env::temp_dir().join(format!("reframe-host-qu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = json!({
        "threads": [
            { "id": "t1", "name": "Alpha", "provider": "openai", "conversationId": "c-1", "folder": "D:/work/app" },
            { "id": "t2", "name": "Linux", "provider": "claude", "conversationId": "c-2", "folder": r"\\wsl.localhost\Ubuntu\home\dev" }
        ]
    });
    std::fs::write(dir.join("threads.json"), threads.to_string()).unwrap();

    let snap = load_threads(&dir);
    assert!(snap.has_wsl);
    assert_eq!(snap.threads["c-1"].name.as_deref(), Some("Alpha"));
    assert_eq!(snap.threads["c-1"].provider.as_deref(), Some("openai"));
    assert!(!snap.threads["c-1"].is_wsl);
    assert!(snap.threads["c-2"].is_wsl);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_quota_readings_maps_all_three_weekly_windows() {
    let dir = std::env::temp_dir().join(format!("reframe-host-qu-quota-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("quota.json");
    let store = json!({
        "schema": 1,
        "providers": {
            "codex": { "history": { "codex:10080": [{ "at": 1000.0, "used": 25.0, "reset": 605800.0 }] } },
            "claude": { "history": { "claude:10080": [{ "at": 1000.0, "used": 40.0, "reset": 605800.0 }] } },
            "antigravity": { "history": { "gemini:10080": [{ "at": 1000.0, "used": 10.0, "reset": 605800.0 }] } }
        }
    });
    std::fs::write(&file, store.to_string()).unwrap();

    let readings = load_quota_readings(&file);
    assert_eq!(readings.openai.len(), 1);
    assert_eq!(readings.openai[0].used, 25.0);
    assert_eq!(readings.claude.len(), 1);
    assert_eq!(readings.claude[0].used, 40.0);
    assert_eq!(readings.gemini.len(), 1);
    assert_eq!(readings.gemini[0].used, 10.0);

    let _ = std::fs::remove_dir_all(&dir);
}
