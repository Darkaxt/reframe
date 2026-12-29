//! Builds the `overview.usage` JSON response from the ledger, quota history and live thread state (U9, U10, #883, #886).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::pricing::{cost_units, normalize_provider, provider_for_model, rates_for};
use super::store::{decode_slice_key, Bucket, FileLedger, Ledger};
use super::windows::{build_windows, segment_for, WEEKLY_WINDOW_SECS};
use super::{ProviderQuotaReadings, ThreadsSnapshot, PROVIDERS};

type CellKey = (&'static str, i64, i64, String, String);

/// Resolves the provider (`openai`, `claude`, `gemini`) for one cell.
fn cell_provider(model: &str, file: &FileLedger, ledger: &Ledger, threads: &ThreadsSnapshot) -> &'static str {
    if let Some(p) = provider_for_model(model) {
        return p;
    }
    if let Some(p) = threads
        .threads
        .get(&file.session_id)
        .and_then(|t| t.provider.as_deref())
    {
        return normalize_provider(p);
    }
    if let Some(p) = ledger.threads.get(&file.session_id).and_then(|t| t.provider.as_deref()) {
        return normalize_provider(p);
    }
    normalize_provider(&file.provider_hint)
}

/// Aggregates buckets across all ledger files (main + subagents) by `(provider, hour, since, session_id, model)`.
fn aggregate_cells(ledger: &Ledger, threads: &ThreadsSnapshot) -> BTreeMap<CellKey, Bucket> {
    let mut all_cells: BTreeMap<CellKey, Bucket> = BTreeMap::new();
    for file in ledger.files.values() {
        for (slice_str, models) in &file.buckets {
            let Some((hour, since)) = decode_slice_key(slice_str) else {
                continue;
            };
            for (model, bucket) in models {
                if bucket.is_empty() {
                    continue;
                }
                let prov = cell_provider(model, file, ledger, threads);
                all_cells
                    .entry((prov, hour, since, file.session_id.clone(), model.clone()))
                    .or_default()
                    .add(bucket);
            }
        }
    }
    all_cells
}

/// Builds one provider's entry in the `overview.usage` response (#883, #886, #895).
#[allow(clippy::too_many_arguments)]
fn build_provider_usage(
    prov_id: &str,
    all_cells: &BTreeMap<CellKey, Bucket>,
    ledger: &Ledger,
    readings: &ProviderQuotaReadings,
    threads: &ThreadsSnapshot,
    live_main: &BTreeSet<String>,
    from: i64,
    to: i64,
    now_sec: i64,
) -> Value {
    let pw = build_windows(readings.for_provider(prov_id), WEEKLY_WINDOW_SECS, now_sec);
    let mut seg_units = vec![0.0_f64; pw.segments.len()];
    let mut unknown_models: BTreeSet<String> = BTreeSet::new();

    for ((p, _hour, since, _sid, model), bucket) in all_cells {
        if *p != prov_id {
            continue;
        }
        let (rates, known) = rates_for(prov_id, model);
        let units = cost_units(
            &rates,
            bucket.input,
            bucket.cached,
            bucket.write_5m,
            bucket.write_1h,
            bucket.output,
        );
        if let Some(idx) = segment_for(&pw.segments, *since) {
            seg_units[idx] += units;
            if !known {
                unknown_models.insert(model.clone());
            }
        }
    }

    let mut provider_threads: BTreeMap<String, Value> = BTreeMap::new();
    let mut cells_out: Vec<Value> = Vec::new();
    for ((p, hour, since, sid, model), bucket) in all_cells {
        if *p != prov_id || *hour < from || *hour >= to {
            continue;
        }
        let (rates, known) = rates_for(prov_id, model);
        if !known {
            unknown_models.insert(model.clone());
        }
        let units = cost_units(
            &rates,
            bucket.input,
            bucket.cached,
            bucket.write_5m,
            bucket.write_1h,
            bucket.output,
        );
        let percent: Value = match segment_for(&pw.segments, *since) {
            Some(idx) => {
                let seg = pw.segments[idx];
                let total = seg_units[idx];
                if total > 0.0 && total.is_finite() {
                    json!((seg.used * (units / total)).clamp(0.0, 100.0))
                } else {
                    json!(0.0)
                }
            }
            None => Value::Null,
        };

        provider_threads.entry(sid.clone()).or_insert_with(|| {
            let live = threads.threads.get(sid);
            let name = live
                .and_then(|t| t.name.clone())
                .or_else(|| ledger.threads.get(sid).and_then(|r| r.name.clone()));
            let gone = live.is_none() && !live_main.contains(sid);
            json!({ "name": name, "sessionId": sid, "gone": gone })
        });

        let mut cell = json!({
            "hour": hour,
            "thread": sid,
            "model": model,
            "requests": bucket.requests,
            "input": bucket.input,
            "cached": bucket.cached,
            "written": bucket.write_5m + bucket.write_1h,
            "output": bucket.output,
            "units": units,
            "percent": percent,
        });
        if since != hour {
            cell["since"] = json!(since);
        }
        cells_out.push(cell);
    }

    let window_json = match pw.current {
        Some(seg) => json!({ "start": seg.start, "reset": seg.reset, "used": seg.used, "at": seg.at }),
        None => Value::Null,
    };
    let resets_in_range: Vec<i64> = pw.resets.into_iter().filter(|&r| r >= from && r < to).collect();

    json!({
        "id": prov_id,
        "window": window_json,
        "resets": resets_in_range,
        "unknownModels": unknown_models.into_iter().collect::<Vec<_>>(),
        "threads": provider_threads,
        "cells": cells_out,
    })
}

/// Builds the exact `overview.usage` JSON response for `hours` (1..=840) at `now_sec`.
pub fn build_usage_response(
    ledger: &Ledger,
    hours: u32,
    filling: bool,
    readings: &ProviderQuotaReadings,
    threads: &ThreadsSnapshot,
    live_main: &BTreeSet<String>,
    now_sec: i64,
) -> Value {
    let hours = i64::from(hours.clamp(1, 840));
    let current_hour = now_sec.div_euclid(3600) * 3600;
    let to = current_hour + 3600;
    let from = to - hours * 3600;

    let all_cells = aggregate_cells(ledger, threads);
    let providers_out: Vec<Value> = PROVIDERS
        .iter()
        .map(|&id| build_provider_usage(id, &all_cells, ledger, readings, threads, live_main, from, to, now_sec))
        .collect();

    let missing: Vec<&str> = if threads.has_wsl { vec!["wsl"] } else { Vec::new() };
    json!({
        "from": from,
        "to": to,
        "filling": filling,
        "updatedAt": ledger.updated_at,
        "missing": missing,
        "providers": providers_out,
    })
}
