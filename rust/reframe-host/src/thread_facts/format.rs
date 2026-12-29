//! Formatting of the thread-facts note, warning line, and management-skill delivery payloads.

use std::path::{Path, PathBuf};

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

/// Maximum character count for the facts note. Its own sentences have fixed limits below it; what is left goes to the list
/// of skills to read before the work they cover.
pub(crate) const FACTS_NOTE_LIMIT: usize = 3_000;
const NAME_LIMIT: usize = 80;
const SKILL_GROUP_LIMIT: usize = 110;
/// The most characters a list of skill files takes in a note.
pub(crate) const POINTERS_LIMIT: usize = 1_500;

/// Claude Code's documented per-hook `additionalContext` limit; above it only 2,000 characters and a file path reach
/// the model.
pub(crate) const CLAUDE_HOOK_TEXT_LIMIT: usize = 10_000;

pub(crate) struct FactsInput<'a> {
    pub identity: &'a ThreadIdentity,
    pub is_agy: bool,
    pub hours: u64,
    pub compaction_count: usize,
    pub last_five_ms: &'a [i64],
    pub now_ms: i64,
    /// Since when every compaction is counted; none when all of the time kept is.
    pub counted_since_ms: Option<i64>,
    pub period_start: Option<&'a PeriodStart>,
    /// Told by the hook of a compaction.
    pub at_compaction: bool,
    /// What the client attached again or the thread opened since.
    pub skills: &'a [(String, AttachedStatus)],
    /// At a compaction: what the thread had before, while it is not known whether the client attaches it again.
    pub unconfirmed: &'a [(String, AttachedStatus)],
    /// Skills that say they must be invoked but have no label, and those of projects the thread is not seen to work on.
    pub read_first: &'a [(String, PathBuf)],
    /// The file with the whole lists of skills, named where a list does not fit.
    pub list_file: &'a str,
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
    let counted_min = input
        .counted_since_ms
        .map(|since| (input.now_ms - since).max(0) / 60_000);
    if let Some(minutes) = counted_min.filter(|&m| m < input.hours as i64 * 60) {
        let span = match minutes {
            0..=1 => "since this minute".to_owned(),
            2..=119 => format!("for the last {minutes} minutes"),
            _ => format!("for the last {} hours", minutes / 60),
        };
        comp_part.push_str(&format!(" (counted only {span}; earlier ones are not known yet)"));
    }
    comp_part.push('.');
    parts.push(comp_part);

    // Start size after previous compaction.
    let mut start_pct: Option<u64> = None;
    if input.is_agy {
        parts.push("Start size is not available for this client.".to_owned());
    } else if let Some(start) = input.period_start {
        let mut s = format!(
            "After the previous compaction it started with {} tokens, ",
            format_number(start.start_tokens)
        );
        match start.compacts_at.filter(|&at| at > 0) {
            Some(at) => {
                let pct = start.start_tokens.saturating_mul(100) / at;
                start_pct = Some(pct);
                s.push_str(&format!(
                    "{pct}% of the {} it held when it compacted by itself",
                    format_number(at)
                ));
            }
            None if start.compacts_within.is_some_and(|(least, _)| least > 0) => {
                let (least, most) = start.compacts_within.unwrap_or_default();
                // The warning takes the share that is certain.
                start_pct = Some(start.start_tokens.saturating_mul(100) / most.max(1));
                s.push_str(&format!(
                    "at most {}% of its room (it held at least {} when it compacted by itself)",
                    start.start_tokens.saturating_mul(100).div_ceil(least),
                    format_number(least)
                ));
            }
            None => {
                s.push_str("and at how many it compacts by itself is not known");
                if let Some(at) = start.before_at {
                    s.push_str(&format!(" yet (the time before: at {})", format_number(at)));
                }
            }
        }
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
    } else {
        parts.push("How full it starts after a compaction is not known yet.".to_owned());
    }

    // Attached skills status (C11, C12).
    if input.is_agy {
        parts.push("This client does not attach skills again after a compaction.".to_owned());
    } else if input.skills.is_empty() && input.unconfirmed.is_empty() {
        let none = if input.at_compaction {
            "It had no skills open that the client would attach again."
        } else {
            "No skills were attached again or opened since."
        };
        parts.push(none.to_owned());
    } else {
        let mut cut = false;
        for (head, skills) in [
            ("Skills attached again or opened since", input.skills),
            (
                "Skills it had open, which the client normally attaches again (not confirmed yet)",
                input.unconfirmed,
            ),
        ] {
            if !skills.is_empty() {
                parts.push(format!("{head} — {}.", group_skills(skills, &mut cut)));
            }
        }
        if cut {
            parts.push(format!("Every one with its state: {}.", input.list_file));
        }
    }

    // Operative skills reminder (C15) and the skills to read before the work they cover (C13, C16).
    parts.push(
        "Operative skills are known by name and must be read in full before the first work in their field after a compaction, also when an old copy is attached.".to_owned(),
    );
    let mut note = format!("{}]", parts.join(" "));
    if let Some(warning) = build_warning(input.compaction_count, input.hours, start_pct) {
        note.push('\n');
        note.push_str(&warning);
    }
    if !input.read_first.is_empty() {
        let lines: Vec<String> = input
            .read_first
            .iter()
            .map(|(name, path)| format!("- {name}: {}", slashed(path)))
            .collect();
        let room = FACTS_NOTE_LIMIT.saturating_sub(note.chars().count() + 1);
        note.push('\n');
        note.push_str(&fit_lines(
            "[Reframe: skills to read in full before any work they cover:",
            &lines,
            room,
            input.list_file,
        ));
    }
    note
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `head`, the lines that fit in `limit` characters, and `]`. When some do not fit, the last line says how many and names
/// the file with all of them.
fn fit_lines(head: &str, lines: &[String], limit: usize, list_file: &str) -> String {
    let rest = |n: usize| format!("- {n} more: read the whole list in {list_file}");
    let mut left = limit.saturating_sub(head.chars().count() + 1);
    let whole = lines.iter().map(|l| l.chars().count() + 1).sum::<usize>() <= left;
    if !whole {
        left = left.saturating_sub(rest(lines.len()).chars().count() + 1);
    }
    let mut out = head.to_owned();
    for (index, line) in lines.iter().enumerate() {
        let size = line.chars().count() + 1;
        if size > left {
            out.push('\n');
            out.push_str(&rest(lines.len() - index));
            break;
        }
        left -= size;
        out.push('\n');
        out.push_str(line);
    }
    out.push(']');
    out
}

fn capped(name: &str) -> String {
    if name.chars().count() <= NAME_LIMIT {
        return name.to_owned();
    }
    name.chars().take(NAME_LIMIT - 1).chain(['…']).collect()
}

fn place(parent_name: Option<&str>) -> String {
    match parent_name {
        Some(parent) => format!("listed under \"{}\"", capped(parent)),
        None => "at the top level".to_owned(),
    }
}

/// The note a thread gets once, with its next prompt, after it changed places in the sidebar. `manager` is the thread
/// at the top above it; `skills` are the management skills its role needs and it does not have. With `room`, the most
/// characters for all of it, their texts are given where they fit; without, or beyond it, the files to read.
pub(crate) fn render_moved(
    before: &Listed,
    now: &ThreadIdentity,
    manager: &str,
    skills: &[&SkillDoc],
    room: Option<usize>,
    list_file: &str,
) -> String {
    let parent = capped(now.parent_name.as_deref().unwrap_or(""));
    let manager = capped(manager);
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
    let mut left = room
        .unwrap_or_default()
        .saturating_sub(note.chars().count() + POINTERS_LIMIT + 1);
    let mut files = Vec::new();
    for skill in skills {
        let text = management_skill_text(skill);
        let size = text.chars().count() + 1;
        if size > left {
            files.push(*skill);
            continue;
        }
        left -= size;
        note.push('\n');
        note.push_str(&text);
    }
    if !files.is_empty() {
        note.push('\n');
        note.push_str(&render_management_skill_pointers(&files, POINTERS_LIMIT, list_file));
    }
    note
}

fn state(status: AttachedStatus) -> &'static str {
    match status {
        AttachedStatus::Current => "current",
        AttachedStatus::Outdated => "outdated",
        AttachedStatus::Cut => "cut",
        AttachedStatus::Uncomparable => "read again (could not be compared)",
    }
}

/// The skills by how their copy compares with the file, each group within [`SKILL_GROUP_LIMIT`]. Sets `cut_names` when a name
/// is left out or shortened.
fn group_skills(attached: &[(String, AttachedStatus)], cut_names: &mut bool) -> String {
    let mut groups = Vec::new();
    for status in [
        AttachedStatus::Current,
        AttachedStatus::Outdated,
        AttachedStatus::Cut,
        AttachedStatus::Uncomparable,
    ] {
        let names: Vec<&str> = attached
            .iter()
            .filter(|(_, s)| *s == status)
            .map(|(name, _)| name.as_str())
            .collect();
        if !names.is_empty() {
            groups.push(format!("{}: {}", state(status), join_capped(&names, cut_names)));
        }
    }
    groups.join("; ")
}

fn join_capped(items: &[&str], cut_names: &mut bool) -> String {
    let mut out = String::new();
    for (idx, item) in items.iter().enumerate() {
        let sep = if idx == 0 { "" } else { ", " };
        if out.chars().count() + sep.len() + item.chars().count() > SKILL_GROUP_LIMIT && idx > 0 {
            out.push_str(&format!(", … (+{} more)", items.len() - idx));
            *cut_names = true;
            break;
        }
        out.push_str(sep);
        out.push_str(&capped(item));
        *cut_names |= item.chars().count() > NAME_LIMIT;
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
            "{compactions} compactions in the last {hours} hours (threshold {FREQUENT_COMPACTIONS_24H}) and a start with at least {pct}% of its room used (threshold {LARGE_START_PERCENT}%)"
        ),
        (true, _, _) => format!(
            "{compactions} compactions in the last {hours} hours (threshold {FREQUENT_COMPACTIONS_24H})"
        ),
        (false, true, Some(pct)) => {
            format!("a start with at least {pct}% of its room used (threshold {LARGE_START_PERCENT}%)")
        }
        _ => return None,
    };
    Some(format!(
        "[Reframe: high context pressure — {reason}. Work in small steps, save findings as you go, do not repeat a broad read, and report the part that grew to the thread that maintains it.]"
    ))
}

/// A management skill's whole text under a line that names it, its version and its folder. That line is how a later look
/// at the transcript finds that the thread has it (transcript.rs): nothing else may start the same way.
fn management_skill_text(skill: &SkillDoc) -> String {
    let folder = skill.path.parent().unwrap_or(&skill.path);
    // The client reads this line too, to leave out its own old copies of the skill: it depends on this exact form.
    format!(
        "[Reframe: management skill {} ({}) — folder: {}]\n{}",
        skill.name,
        skill.hash8,
        slashed(folder),
        skill.raw
    )
}

/// Formats a management skill for a hook entry of its own: its text when it fits within [`CLAUDE_HOOK_TEXT_LIMIT`]
/// characters, otherwise the file to read in full before any other work.
pub(crate) fn render_claude_management_skill(skill: &SkillDoc) -> String {
    let full = management_skill_text(skill);
    if full.chars().count() <= CLAUDE_HOOK_TEXT_LIMIT {
        return full;
    }
    format!(
        "[Reframe: the management skill {} ({}) is too long for this note; read {} in full before any other work.]",
        skill.name,
        skill.hash8,
        slashed(&skill.path)
    )
}

fn skill_files(skills: &[&SkillDoc]) -> Vec<String> {
    skills
        .iter()
        .map(|s| format!("- {} ({}): {}", s.name, s.hash8, slashed(&s.path)))
        .collect()
}

/// The management skills to read from their files, in at most `limit` characters.
pub(crate) fn render_management_skill_pointers(skills: &[&SkillDoc], limit: usize, list_file: &str) -> String {
    fit_lines(
        "[Reframe: management skills for your role — read each file in full before any other work:",
        &skill_files(skills),
        limit,
        list_file,
    )
}

/// The management skills whose current text the client normally attaches again by itself: its hook cannot see yet whether
/// it did, and whole.
pub(crate) fn render_management_skill_checks(skills: &[&SkillDoc], limit: usize, list_file: &str) -> String {
    fit_lines(
        "[Reframe: management skills for your role that the client normally attaches again after a compaction. Where one's \
         text is missing or ends cut, read its file in full before any other work:",
        &skill_files(skills),
        limit,
        list_file,
    )
}

/// A skill the thread has or had, how that copy compares with the skill's file, and whether it is known to have it now.
pub(crate) type HeldSkill = (String, AttachedStatus, bool);

/// The file behind a list that did not fit in a note.
pub(crate) fn render_skill_list(
    role: Role,
    management: &[&SkillDoc],
    read_first: &[(String, PathBuf)],
    held: &[HeldSkill],
) -> String {
    let held: Vec<String> = held
        .iter()
        .map(|(name, status, sure)| {
            let doubt = if *sure {
                ""
            } else {
                " (not confirmed that it was attached again)"
            };
            format!("- {name}: {}{doubt}", state(*status))
        })
        .collect();
    let read_first: Vec<String> = read_first
        .iter()
        .map(|(name, path)| format!("- {name}: {}", slashed(path)))
        .collect();
    format!(
        "# Skills of this thread\n\nManagement skills for its role ({}), read in full after every start and compaction:\n\n{}\n\n\
         Skills to read in full before any work they cover:\n\n{}\n\n\
         Its copies of skills at the last look, compared with their files:\n\n{}\n",
        role.label(),
        skill_files(management).join("\n"),
        read_first.join("\n"),
        held.join("\n")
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

#[cfg(test)]
mod tests {
    use super::super::skills::SkillKind;
    use super::*;

    /// The client leaves out its own old copies of a skill by this line, so a change here needs one there.
    #[test]
    fn the_line_above_a_management_skill_keeps_its_form() {
        let skill = SkillDoc {
            name: "manager".into(),
            kind: SkillKind::Management {
                roles: vec!["manager".into()],
            },
            unlabelled_must_invoke: false,
            projects: None,
            path: "C:\\s\\manager\\SKILL.md".into(),
            raw: "Rules.".into(),
            body: "Rules.".into(),
            hash8: "0a1b2c3d".into(),
        };
        assert_eq!(
            render_claude_management_skill(&skill),
            "[Reframe: management skill manager (0a1b2c3d) \u{2014} folder: C:/s/manager]\nRules."
        );
    }
}
