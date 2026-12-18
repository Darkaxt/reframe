// Port of OpenClaude graph.ts and pagerank.ts at 2fb88b8:
// https://github.com/Twigpine/openclaude/tree/2fb88b8/src/context/repoMap

use super::FileTags;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_FANOUT: usize = 100;
const MAX_FILES: usize = 100_000;
const MAX_DEFINITION_PAIRS: usize = 1_000_000;
const MAX_EDGES: usize = 1_000_000;
const ALPHA: f64 = 0.85;

fn common(name: &str) -> bool {
    matches!(
        name,
        "map"
            | "get"
            | "set"
            | "value"
            | "key"
            | "data"
            | "result"
            | "error"
            | "name"
            | "type"
            | "id"
            | "index"
            | "item"
            | "items"
            | "list"
            | "options"
            | "config"
            | "args"
            | "params"
            | "props"
            | "state"
            | "event"
            | "callback"
            | "handler"
            | "fn"
            | "func"
            | "self"
            | "this"
            | "ctx"
            | "context"
            | "req"
            | "res"
            | "next"
            | "err"
            | "msg"
            | "obj"
            | "arr"
            | "str"
            | "num"
            | "val"
            | "init"
            | "start"
            | "stop"
            | "run"
            | "main"
            | "test"
            | "setup"
            | "teardown"
            | "constructor"
            | "toString"
            | "valueOf"
            | "length"
            | "size"
            | "count"
            | "push"
            | "pop"
            | "shift"
            | "filter"
            | "reduce"
            | "forEach"
            | "find"
            | "log"
            | "warn"
            | "info"
            | "debug"
            | "trace"
    )
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("repo map ranking cancelled".into());
    }
    Ok(())
}

pub(super) fn rank(files: &[FileTags], focus: &[String], cancel: &AtomicBool) -> Result<Vec<usize>, String> {
    check_cancel(cancel)?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    if files.len() > MAX_FILES {
        return Err("repo map ranking file limit exceeded".into());
    }

    let mut nodes = HashMap::new();
    let mut first_indices = Vec::new();
    let mut definitions: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut definition_pairs = 0;
    for (index, file) in files.iter().enumerate() {
        check_cancel(cancel)?;
        let node = *nodes.entry(file.path.as_str()).or_insert_with(|| {
            first_indices.push(index);
            first_indices.len() - 1
        });
        for tag in &file.tags {
            check_cancel(cancel)?;
            if !tag.definition {
                continue;
            }
            let targets = definitions.entry(tag.name.as_str()).or_default();
            // Keep at most one more than the fanout limit: the extra entry marks
            // a symbol whose references must be ignored entirely.
            if targets.len() <= MAX_FANOUT && !targets.contains(&node) {
                if definition_pairs == MAX_DEFINITION_PAIRS {
                    return Err("repo map ranking definition limit exceeded".into());
                }
                targets.push(node);
                definition_pairs += 1;
            }
        }
    }

    let order = first_indices.len();
    let mut edges = vec![BTreeMap::<usize, f64>::new(); order];
    let mut edge_count = 0;
    for file in files {
        check_cancel(cancel)?;
        let source = nodes[file.path.as_str()];
        let outgoing = &mut edges[source];
        for tag in &file.tags {
            check_cancel(cancel)?;
            if tag.definition {
                continue;
            }
            let Some(targets) = definitions.get(tag.name.as_str()) else {
                continue;
            };
            if targets.len() > MAX_FANOUT || targets.len() == files.len() {
                continue;
            }
            let idf = (files.len() as f64 / targets.len() as f64).ln();
            let weight = if common(&tag.name) { idf * 0.1 } else { idf };
            for &target in targets {
                if target == source {
                    continue;
                }
                match outgoing.entry(target) {
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        *entry.get_mut() += weight;
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        if edge_count == MAX_EDGES {
                            return Err("repo map ranking edge limit exceeded".into());
                        }
                        entry.insert(weight);
                        edge_count += 1;
                    }
                }
            }
        }
    }
    drop(definitions);
    drop(nodes);

    let n = order as f64;
    let uniform = 1.0 / n;
    let totals: Vec<f64> = edges.iter().map(|row| row.values().sum()).collect();
    let mut scores = vec![uniform; order];
    let mut next = vec![0.0; order];
    let mut converged = false;
    for _ in 0..100 {
        check_cancel(cancel)?;
        next.fill(0.0);
        let mut dangling = 0.0;
        for (source, row) in edges.iter().enumerate() {
            check_cancel(cancel)?;
            if row.is_empty() {
                dangling += scores[source];
            } else {
                let share = ALPHA * scores[source] / totals[source];
                for (&target, &weight) in row {
                    next[target] += share * weight;
                }
            }
        }
        let base = (1.0 - ALPHA) * uniform + ALPHA * dangling * uniform;
        let mut error = 0.0;
        for (score, old) in next.iter_mut().zip(&scores) {
            *score += base;
            error += (*score - old).abs();
        }
        std::mem::swap(&mut scores, &mut next);
        if error < n * 1e-6 {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err("repo map PageRank failed to converge".into());
    }

    if !focus.is_empty() {
        let mut normalized = HashSet::new();
        for raw in focus {
            check_cancel(cancel)?;
            let path = raw.trim().replace('\\', "/");
            let path = path.strip_prefix("./").unwrap_or(&path);
            if !path.is_empty() {
                normalized.insert(path.to_owned());
            }
        }
        let focused: Vec<bool> = first_indices
            .iter()
            .map(|&index| {
                let path = files[index].path.as_str();
                normalized.contains(path)
                    || path
                        .match_indices('/')
                        .any(|(i, _)| normalized.contains(&path[..i]) || normalized.contains(&path[..=i]))
            })
            .collect();
        let mut powers: Vec<i32> = focused.iter().map(|&yes| if yes { 2 } else { 0 }).collect();
        // A focused node boosts each distinct neighbor (in either direction)
        // once. Reciprocal edges were already handled by the first direction.
        for (source, row) in edges.iter().enumerate() {
            check_cancel(cancel)?;
            for &target in row.keys() {
                if (!focused[source] && !focused[target]) || (source > target && edges[target].contains_key(&source)) {
                    continue;
                }
                if focused[source] {
                    powers[target] += 1;
                }
                if focused[target] {
                    powers[source] += 1;
                }
            }
        }
        if powers.iter().any(|&power| power > 308) {
            // Compare in log space when multiplying directly could overflow.
            for (score, power) in scores.iter_mut().zip(powers) {
                *score = score.log10() + f64::from(power);
            }
        } else {
            for (score, power) in scores.iter_mut().zip(powers) {
                *score *= 10_f64.powi(power);
            }
        }
    }

    let mut ranked: Vec<usize> = (0..order).collect();
    ranked.sort_unstable_by(|&left, &right| scores[right].total_cmp(&scores[left]).then(left.cmp(&right)));
    check_cancel(cancel)?;
    Ok(ranked.into_iter().map(|node| first_indices[node]).collect())
}

#[cfg(test)]
mod tests {
    use super::super::Tag;
    use super::*;

    #[test]
    fn directory_focus_moves_an_isolated_file_above_a_referenced_definition() {
        let tag = |definition| Tag {
            name: "Helper".into(),
            definition,
            line: 1,
            signature: String::new(),
        };
        let files = [
            FileTags {
                path: "src/tools/isolated.ts".into(),
                tags: vec![],
            },
            FileTags {
                path: "src/core.ts".into(),
                tags: vec![tag(false)],
            },
            FileTags {
                path: "src/helper.ts".into(),
                tags: vec![tag(true)],
            },
        ];
        let cancel = AtomicBool::new(false);
        assert_eq!(rank(&files, &[], &cancel).unwrap(), [2, 0, 1]);
        assert_eq!(rank(&files, &[" .\\src\\tools\\ ".into()], &cancel).unwrap(), [0, 2, 1]);
        cancel.store(true, Ordering::Relaxed);
        assert!(rank(&files, &[], &cancel).is_err());
    }
}
