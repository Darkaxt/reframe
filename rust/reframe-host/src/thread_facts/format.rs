//! Formatting of the thread-facts note, warning line, and management-skill delivery payloads.

use std::path::PathBuf;

use super::role::{Role, ThreadIdentity};
use super::skills::{AttachedStatus, SkillDoc};
use super::store::Listed;
use super::transcript::PeriodStart;

/// Measured over 28 days (1,877 full periods across 71 threads): 55 of 384 thread-days had 10 or more compactions,
/// 20 had 20 or more, and the highest had 48.
pub(crate) const FREQUENT_COMPACTIONS_24H: usize = 10;

/// In the thread with the most compactions, a new period began at ~146,000 of 363,000 tokens (40%), up from ~124,000
/// four days earlier.
pub(crate) const LARGE_START_PERCENT: u64 = 40;

/// Maximum character count for the facts note.
pub(crate) const FACTS_NOTE_LIMIT: usize = 1_500;

/// Claude Code's documented per-hook `additionalContext` limit; above it only 2,000 characters and a file path reach
/// the model.
pub(crate) const CLAUDE_HOOK_TEXT_LIMIT: usize = 10_000;

pub(crate) struct FactsInput<'a> {
    pub identity: &'a ThreadIdentity,
    pub is_agy: bool,
    pub hours: u64,
    pub compaction_count: usize,
    pub last_five_ms: &'a [i64],
    pub seeded: bool,
    pub counting_since_ms: Option<i64>,
    pub period_start: Option<&'a PeriodStart>,
    pub attached_skills: &'a [(String, AttachedStatus)],
    pub unlabelled_must_invoke: &'a [(String, PathBuf)],
    pub local_offset: &'a dyn Fn(i64) -> i32,
}

/// Renders the main facts note (under [`FACTS_NOTE_LIMIT`] characters) plus the optional warning line when thresholds
/// are reached.
pub(crate) fn render_facts(input: &FactsInput<'_>) -> String {
    let where_text = place(input.identity.parent_name.as_deref());
    let mut parts = vec![format!(
        "[Reframe: about this thread. Role: {}, {}.",
        input.identity.role.label(),
        where_text
    )];

    // Compaction frequency and times.
    let hour_unit = if input.hours == 1 { "hour" } else { "hours" };
    let time_unit = if input.compaction_count == 1 { "time" } else { "times" };
    let mut comp_part = format!(
        "Compacted {} {time_unit} in the last {} {hour_unit}",
        input.compaction_count, input.hours
    );
    if !input.last_five_ms.is_empty() {
        let times: Vec<String> = input
            .last_five_ms
            .iter()
            .map(|&ms| format_local_hhmm(ms, input.local_offset))
            .collect();
        let label = match times.len() {
            1 => "last",
            2 => "last two",
            3 => "last three",
            4 => "last four",
            _ => "last five",
        };
        comp_part.push_str(&format!("; {label}: {} (local time)", times.join(", ")));
    }
    if !input.seeded {
        if let Some(since) = input.counting_since_ms {
            comp_part.push_str(&format!(
                " (counting since {} local time)",
                format_local_hhmm(since, input.local_offset)
            ));
        }
    }
    comp_part.push('.');
    parts.push(comp_part);

    // Start size after previous compaction.
    let mut start_pct: Option<u64> = None;
    if input.is_agy {
        parts.push("Start size is not available for this client.".to_owned());
    } else if let Some(start) = input.period_start {
        let mut s = match start.window_tokens.filter(|&w| w > 0) {
            Some(window) => {
                let pct = ((start.start_tokens as f64 / window as f64) * 100.0).round() as u64;
                start_pct = Some(pct);
                format!(
                    "After the previous compaction it started with {} of {} tokens ({pct}%)",
                    format_number(start.start_tokens),
                    format_number(window)
                )
            }
            None => format!(
                "After the previous compaction it started with {} tokens",
                format_number(start.start_tokens)
            ),
        };
        if !start.largest_parts.is_empty() {
            let mut items = Vec::new();
            for (idx, (label, chars)) in start.largest_parts.iter().take(4).enumerate() {
                if idx == 0 {
                    items.push(format!("{label} {} characters", format_number(*chars)));
                } else {
                    items.push(format!("{label} {}", format_number(*chars)));
                }
            }
            s.push_str(&format!("; largest parts: {}", items.join(", ")));
        }
        s.push('.');
        parts.push(s);
    }

    // Attached skills status (C11, C12).
    if input.is_agy {
        parts.push("This client does not attach skills again after a compaction.".to_owned());
    } else if input.attached_skills.is_empty() {
        parts.push("No skills were attached again.".to_owned());
    } else {
        parts.push(format_attached_skills(input.attached_skills, 360));
    }

    // Operative skills reminder (C15) and unlabelled must-invoke skills (C13).
    parts.push(
        "Operative skills are known by name and must be read in full before the first work in their field after a compaction, also when an old copy is attached.".to_owned(),
    );
    // The warning first: a long list of skills must not push it past the limit.
    let mut extra_lines: Vec<String> = Vec::new();
    extra_lines.extend(build_warning(input.compaction_count, input.hours, start_pct));
    for (name, path) in input.unlabelled_must_invoke {
        let p = path.to_string_lossy().replace('\\', "/");
        extra_lines.push(format!(
            "Unlabelled skill {name} ({p}): read in full before any work it covers."
        ));
    }

    let mut main = format!("{}]", parts.join(" "));
    let suffix = if extra_lines.is_empty() {
        String::new()
    } else {
        format!("\n{}", extra_lines.join("\n"))
    };
    let main_budget = FACTS_NOTE_LIMIT.saturating_sub(suffix.chars().count());
    if main.chars().count() > main_budget && main_budget > 20 {
        let mut trimmed: String = main.chars().take(main_budget - 2).collect();
        trimmed.push_str("…]");
        main = trimmed;
    }
    let combined = format!("{main}{suffix}");
    if combined.chars().count() <= FACTS_NOTE_LIMIT {
        combined
    } else {
        let mut cut: String = combined.chars().take(FACTS_NOTE_LIMIT - 1).collect();
        cut.push('…');
        cut
    }
}

fn place(parent_name: Option<&str>) -> String {
    match parent_name {
        Some(parent) => format!("listed under \"{parent}\""),
        None => "at the top level".to_owned(),
    }
}

/// The note a thread gets once, with its next prompt, after it changed places in the sidebar. `manager` is the thread
/// at the top above it; `skills` are the management skills its role needs and its former one did not.
pub(crate) fn render_moved(before: &Listed, now: &ThreadIdentity, manager: &str, skills: &[&SkillDoc]) -> String {
    let parent = now.parent_name.as_deref().unwrap_or("");
    let change = match now.role {
        Role::Manager => "You now run your own audits (request_audit, with an auditor of your own), deploy your own \
                          changes and report to the user; no thread awaits your reports."
            .to_owned(),
        Role::Auditor => format!("You audit for \"{manager}\"; your verdicts and reports go to \"{parent}\"."),
        Role::Worker => format!("Your reports go to \"{parent}\". You open no threads and deploy nothing."),
        _ => format!(
            "Your reports go to \"{parent}\", which now manages you (goal, model, name, folder). You don't run audits or \
             deploy: hand your verified changes to it; the manager \"{manager}\" audits and deploys them."
        ),
    };
    let mut note = format!(
        "[Reframe: this thread has a new place in the sidebar. Before: {}, {}. Now: {}, {}. {change}]",
        before.role,
        place(before.parent_name.as_deref()),
        now.role.label(),
        place(now.parent_name.as_deref()),
    );
    if !skills.is_empty() {
        note.push('\n');
        note.push_str(&render_management_skill_pointers(skills));
    }
    note
}

fn format_attached_skills(attached: &[(String, AttachedStatus)], budget: usize) -> String {
    let mut current = Vec::new();
    let mut outdated = Vec::new();
    let mut cut = Vec::new();
    let mut uncomparable = Vec::new();
    for (name, status) in attached {
        match status {
            AttachedStatus::Current => current.push(name.clone()),
            AttachedStatus::Outdated => outdated.push(name.clone()),
            AttachedStatus::Cut => cut.push(name.clone()),
            AttachedStatus::Uncomparable => uncomparable.push(name.clone()),
        }
    }
    let mut groups = Vec::new();
    if !current.is_empty() {
        groups.push(format!("current: {}", join_capped(&current, budget / 2)));
    }
    if !outdated.is_empty() {
        groups.push(format!("outdated: {}", join_capped(&outdated, budget / 2)));
    }
    if !cut.is_empty() {
        groups.push(format!("cut: {}", join_capped(&cut, budget / 2)));
    }
    if !uncomparable.is_empty() {
        groups.push(format!(
            "read again (could not be compared): {}",
            join_capped(&uncomparable, budget / 2)
        ));
    }
    format!("Attached skills — {}.", groups.join("; "))
}

fn join_capped(items: &[String], budget: usize) -> String {
    let mut out = String::new();
    for (idx, item) in items.iter().enumerate() {
        let sep = if idx == 0 { "" } else { ", " };
        if out.chars().count() + sep.len() + item.chars().count() > budget && idx > 0 {
            let remaining = items.len() - idx;
            out.push_str(&format!(", … (+{remaining} more)"));
            break;
        }
        out.push_str(sep);
        out.push_str(item);
    }
    out
}

fn build_warning(compactions: usize, hours: u64, start_pct: Option<u64>) -> Option<String> {
    let high_compactions = hours <= 24 && compactions >= FREQUENT_COMPACTIONS_24H;
    let high_start = start_pct.is_some_and(|p| p >= LARGE_START_PERCENT);
    if !high_compactions && !high_start {
        return None;
    }
    let reason = match (high_compactions, high_start, start_pct) {
        (true, true, Some(pct)) => format!(
            "{compactions} compactions in the last {hours} hours (threshold {FREQUENT_COMPACTIONS_24H}) and start at {pct}% of the window (threshold {LARGE_START_PERCENT}%)"
        ),
        (true, _, _) => format!(
            "{compactions} compactions in the last {hours} hours (threshold {FREQUENT_COMPACTIONS_24H})"
        ),
        (false, true, Some(pct)) => {
            format!("start at {pct}% of the window (threshold {LARGE_START_PERCENT}%)")
        }
        _ => return None,
    };
    Some(format!(
        "[Reframe: high context pressure — {reason}. Work in small steps, save findings as you go, do not repeat a broad read, and report the part that grew to the thread that maintains it.]"
    ))
}

/// Formats a management skill for a Claude Code hook entry: inline text when it fits within [`CLAUDE_HOOK_TEXT_LIMIT`]
/// characters (including the heading line naming the skill and its absolute folder), otherwise a pointer naming the
/// file to read in full before any other work.
pub(crate) fn render_claude_management_skill(skill: &SkillDoc) -> String {
    let path = skill.path.to_string_lossy().replace('\\', "/");
    let folder = skill
        .path
        .parent()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| path.clone());
    let heading = format!(
        "[Reframe: management skill {} ({}) — folder: {}]\n",
        skill.name, skill.hash8, folder
    );
    let full = format!("{heading}{}", skill.raw);
    if full.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT {
        full
    } else {
        format!(
            "[Reframe: management skill {} ({}) exceeds the hook text limit; read {} in full before any other work.]",
            skill.name, skill.hash8, path
        )
    }
}

/// Formats overflow management skills when there are more skills than dedicated hook slots.
pub(crate) fn render_management_skill_pointers(skills: &[&SkillDoc]) -> String {
    let lines: Vec<String> = skills
        .iter()
        .map(|s| {
            let path = s.path.to_string_lossy().replace('\\', "/");
            format!("- {} ({}): {}", s.name, s.hash8, path)
        })
        .collect();
    format!(
        "[Reframe: management skills for your role — read each file in full before any other work:\n{}]",
        lines.join("\n")
    )
}

/// Formats a UTC millisecond timestamp as `HH:MM` in local time.
pub(crate) fn format_local_hhmm(ms: i64, local_offset: &dyn Fn(i64) -> i32) -> String {
    let offset_min = i64::from(local_offset(ms));
    let local_sec = ms.div_euclid(1_000) + offset_min * 60;
    let day_sec = local_sec.rem_euclid(86_400);
    let hour = day_sec / 3_600;
    let minute = (day_sec % 3_600) / 60;
    format!("{hour:02}:{minute:02}")
}

/// Formats an unsigned integer with comma thousands separators (`146000` -> `"146,000"`).
pub(crate) fn format_number(n: u64) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}
