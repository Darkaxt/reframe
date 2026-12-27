//! Per-user search settings and reservations. Never put search keys in the process environment.
use super::*;
use fs2::FileExt;
use std::io::Write;
use time::OffsetDateTime;

pub(super) fn directory() -> Result<PathBuf> {
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing local application data")?);
    if !root.is_absolute() {
        return Err("Invalid local application data directory".into());
    }
    Ok(root.join("ReframeAgent"))
}

fn load(path: &Path) -> Result<Value> {
    let mut data = Vec::new();
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"version":1,"keys":{},"usage":{}})),
        Err(_) => return Err("Cannot read search settings".into()),
    };
    file.take(1024 * 1024 + 1)
        .read_to_end(&mut data)
        .map_err(|_| "Cannot read search settings")?;
    if data.len() > 1024 * 1024 {
        return Err("Search settings too large".into());
    }
    let mut plain = vault::crypt(&mut data, false)?;
    let decoded = serde_json::from_slice::<Value>(&plain);
    plain.fill(0);
    let state = decoded.map_err(|_| "Invalid search settings")?;
    if state["version"] != 1 || !state["keys"].is_object() || !state["usage"].is_object() {
        return Err("Invalid search settings format".into());
    }
    Ok(state)
}

pub(super) fn read() -> Result<Value> {
    load(&directory()?.join("search.dpapi"))
}

pub(super) fn update<T>(dir: &Path, change: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
    locked_update(dir, false, change)
}

fn locked_update<T>(dir: &Path, settling: bool, change: impl FnOnce(&mut Value) -> Result<T>) -> Result<T> {
    fs::create_dir_all(dir).map_err(|_| "Cannot create search settings directory")?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("search.lock"))
        .map_err(|_| "Cannot open search settings lock")?;
    // A competing reservation may fail closed; a definite response must retire its ID.
    if settling {
        lock.lock_exclusive()
    } else {
        lock.try_lock_exclusive()
    }
    .map_err(|_| "Search settings busy; no change made")?;
    let path = dir.join("search.dpapi");
    let mut state = load(&path)?;
    let value = change(&mut state)?;
    let mut bytes = serde_json::to_vec(&state).map_err(|_| "Invalid search settings")?;
    let encrypted = vault::crypt(&mut bytes, true);
    bytes.fill(0);
    let encrypted = encrypted?;
    if encrypted.len() > 1024 * 1024 {
        return Err("Search settings too large".into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| "Cannot prepare search settings")?;
    tmp.write_all(&encrypted)
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| "Cannot save search settings")?;
    tmp.persist(&path).map_err(|_| "Cannot replace search settings")?;
    if load(&path)? != state {
        return Err("Could not verify search settings".into());
    }
    Ok(value)
}

fn month(now: i64) -> Result<String> {
    let t = OffsetDateTime::from_unix_timestamp(now).map_err(|_| "Invalid search clock")?;
    Ok(format!("{:04}-{:02}", t.year(), u8::from(t.month())))
}

fn number(obj: &Value, key: &str) -> Result<u64> {
    obj[key].as_u64().ok_or_else(|| "Invalid search budget".into())
}

fn time_field(obj: &Value, key: &str) -> Result<i64> {
    obj[key].as_i64().ok_or_else(|| "Missing search grant interval".into())
}

// A fresh confirmation can lower remaining credit, never reset an existing grant.
pub(super) fn confirm(state: &mut Value, mut proof: Value, now: i64) -> Result<()> {
    for key in ["account", "grant"] {
        let s = proof[key].as_str().ok_or("Missing account or grant reference")?;
        if s.is_empty() || s.len() > 128 || !s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)) {
            return Err("Expected a short account and grant reference".into());
        }
    }
    if proof["promo_only"] != true
        || time_field(&proof, "start")? > now
        || time_field(&proof, "end")? <= now
        || state["keys"]["BRAVE_API_KEY"]
            .as_str()
            .is_none_or(|k| k.trim().is_empty())
    {
        return Err("A dedicated saved Brave key and current promo-only grant are required".into());
    }
    let balance = number(&proof, "remaining")?.min(1000);
    let id = format!(
        "{}:{}",
        proof["account"].as_str().unwrap(),
        proof["grant"].as_str().unwrap()
    );
    // A provider can account for an in-flight call against a newly issued grant.
    // Already known grants have had those reservations charged at dispatch.
    let usage = &mut state["usage"];
    check_clock(usage, now)?;
    let outstanding = match usage.get("brave") {
        None => 0,
        Some(v) => v["pending"].as_object().ok_or("Invalid pending reservations")?.len() as u64,
    };
    let grants = &mut usage["grants"];
    let remaining = match grants.get(&id) {
        None => balance.saturating_sub(outstanding),
        Some(v) => v.as_u64().ok_or("Invalid grant balance")?.min(balance),
    };
    grants[&id] = json!(remaining);
    proof["identity"] = json!(id);
    proof["verified"] = json!(now);
    state["proof"] = proof;
    Ok(())
}

fn check_clock(usage: &mut Value, now: i64) -> Result<()> {
    if let Some(last) = usage.get("clock") {
        if last.as_i64().ok_or("Invalid budget clock")? > now {
            return Err("Search clock moved backwards".into());
        }
    }
    usage["clock"] = json!(now);
    Ok(())
}

fn reserve(state: &mut Value, name: &str, now: i64) -> Result<String> {
    let current = month(now)?;
    let cap = number(&state["limits"], name)?;
    let usage = &mut state["usage"];
    check_clock(usage, now)?;
    let ledger = &mut usage[name];
    if ledger.is_null() {
        *ledger = json!({"month":current,"used":0,"pending":{}});
    }
    let pending = ledger["pending"].as_object().ok_or("Invalid pending reservations")?;
    let used = if ledger["month"] == current {
        number(ledger, "used")?
    } else {
        pending.len() as u64
    };
    if used >= cap || (name == "brave" && used >= 1000) {
        return Err("Monthly search allowance exhausted".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    ledger["month"] = json!(current);
    ledger["used"] = json!(used + 1);
    ledger["pending"][&id] = json!(now);
    if name == "brave" {
        let proof = &state["proof"];
        let verified = time_field(proof, "verified")?;
        if proof["promo_only"] != true
            || now < verified
            || now - verified >= 86400
            || now >= time_field(proof, "end")?
            || now < time_field(proof, "start")?
        {
            return Err("Brave promo-only confirmation missing or expired".into());
        }
        let key = proof["identity"].as_str().ok_or("Missing grant identity")?;
        let left = number(&state["usage"]["grants"], key)?
            .checked_sub(1)
            .ok_or("Free Brave grant exhausted")?;
        let key = key.to_owned();
        state["usage"]["grants"][key] = json!(left);
    }
    Ok(id)
}

pub(super) struct Reservation {
    dir: PathBuf,
    name: String,
    id: String,
}
impl Reservation {
    pub(super) fn take(dir: &Path, name: &str, snapshot: &Value) -> Result<Self> {
        let id = update(dir, |state| {
            if ["keys", "proof", "limits", "mode"]
                .iter()
                .any(|k| state[*k] != snapshot[*k])
            {
                return Err("Search settings changed; request fresh approval".into());
            }
            reserve(state, name, OffsetDateTime::now_utc().unix_timestamp())
        })?;
        Ok(Self {
            dir: dir.to_owned(),
            name: name.into(),
            id,
        })
    }
    // Only settle after a definite response. Failure to settle remains conservatively charged.
    pub(super) fn settle(self) -> Result<()> {
        locked_update(&self.dir, true, |state| {
            let now = OffsetDateTime::now_utc().unix_timestamp();
            check_clock(&mut state["usage"], now)?;
            let ledger = &mut state["usage"][&self.name];
            let current = month(now)?;
            if ledger["month"] != current {
                let count = ledger["pending"].as_object().ok_or("Invalid reservations")?.len();
                ledger["month"] = json!(current);
                ledger["used"] = json!(count);
            }
            ledger["pending"]
                .as_object_mut()
                .and_then(|m| m.remove(&self.id))
                .ok_or("Missing reservation")?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switching_grants_cannot_reset_month_or_replenish_credit() {
        let mut state = json!({"keys":{"BRAVE_API_KEY":"synthetic"},"limits":{"brave":2},"usage":{}});
        let proof = json!({"grant":"A","account":"one","remaining":1,"start":1,"end":10000,"promo_only":true});
        confirm(&mut state, proof.clone(), 10).unwrap();
        reserve(&mut state, "brave", 11).unwrap();
        confirm(&mut state, proof.clone(), 12).unwrap();
        assert!(reserve(&mut state.clone(), "brave", 13).is_err());
        let mut second = proof;
        second["grant"] = json!("B");
        let mut outstanding = state.clone();
        confirm(&mut outstanding, second.clone(), 14).unwrap();
        assert!(reserve(&mut outstanding, "brave", 15).is_err());
        state["usage"]["brave"]["pending"] = json!({});
        confirm(&mut state, second, 14).unwrap();
        reserve(&mut state, "brave", 15).unwrap();
        assert_eq!(state["usage"]["brave"]["used"], 2);
        assert!(reserve(&mut state, "brave", 16).is_err());
    }
    #[test]
    fn only_one_process_can_spend_the_last_credit() {
        use std::process::{Command, Stdio};
        const CHILD: &str = "REFRAME_TEST_RESERVATION_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let mut path = String::new();
            std::io::stdin().read_line(&mut path).unwrap();
            let dir = Path::new(path.trim_end());
            let snapshot = load(&dir.join("search.dpapi")).unwrap();
            if Reservation::take(dir, "brave", &snapshot).is_ok() {
                println!("DISPATCH_GRANTED");
            }
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let snapshot = update(dir, |state| {
            state["keys"] = json!({"BRAVE_API_KEY":"synthetic"});
            state["limits"] = json!({"brave":1000});
            confirm(
                state,
                json!({"grant":"A","account":"one","remaining":1,"start":now,"end":now+3600,"promo_only":true}),
                now,
            )?;
            Ok(state.clone())
        })
        .unwrap();
        let mut children = [(); 2].map(|_| {
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "search::store::tests::only_one_process_can_spend_the_last_credit",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        });
        for child in &mut children {
            writeln!(child.stdin.take().unwrap(), "{}", dir.display()).unwrap();
        }
        let granted = children
            .into_iter()
            .map(|child| {
                let output = child.wait_with_output().unwrap();
                assert!(output.status.success());
                usize::from(String::from_utf8_lossy(&output.stdout).contains("DISPATCH_GRANTED"))
            })
            .sum::<usize>();
        assert_eq!(granted, 1);
        assert!(Reservation::take(dir, "brave", &snapshot).is_err());
        assert_eq!(load(&dir.join("search.dpapi")).unwrap()["usage"]["brave"]["used"], 1);
    }

    #[test]
    fn outstanding_send_counts_against_new_month() {
        let mut state = json!({"limits":{"gemini":1},"usage":{}});
        reserve(&mut state, "gemini", 2678399).unwrap();
        assert!(reserve(&mut state, "gemini", 2678400).is_err());
        assert!(reserve(&mut state, "gemini", 1).is_err());
    }
}
