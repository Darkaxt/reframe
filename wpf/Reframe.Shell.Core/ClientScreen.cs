using System.Globalization;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Where a thread's client stands: at its prompt; at one too tall to be shown whole, which it says itself; at the menu it shows
/// after a refusal for a usage limit; at something else that takes the keys (a dialog, a question, another menu); or at a screen that is not known.</summary>
public enum Standing { Prompt, Cropped, LimitMenu, Other, Unknown }

/// <summary>
/// Reads off a thread's screen whether what is typed now goes in its prompt. Gemini's client keeps its prompt on the screen, and
/// empty, above a menu that takes the keys: after a refusal for the limit "Upgrade your plan" is chosen there, and Enter opens the
/// page in the browser (#924). So what stands below the prompt counts too, and nothing turns a menu into a prompt (#926).
/// </summary>
public static partial class ClientScreen
{
    /// <param name="Text">What stands in the prompt, without a suggestion; of a cropped one its shown rows.</param>
    /// <param name="HiddenCells">How many characters at most the rows above a cropped prompt's hold.</param>
    /// <param name="Stashed">A text of the user's was put away (Ctrl+S): it comes back in the prompt after the next one sent.</param>
    /// <param name="Survey">The survey of Gemini's client stands beside the prompt: a paste dismisses it, an Enter could answer it.</param>
    public readonly record struct Look(Standing At, string Text, int HiddenCells = 0, bool Stashed = false, bool Survey = false);

    [GeneratedRegex(@"\b(?:enter|return)\s+(?:to\s+)?(?:select|confirm|submit|continue|choose)\b|\besc\s+(?:to\s+)?(?:close|cancel|exit|dismiss|go back)\b|↑/↓\s+navigate|[\[(]y/n[\])]|^\s*Keyboard:|^Antigravity CLI\s{2}", RegexOptions.IgnoreCase)]
    private static partial Regex Menu();
    [GeneratedRegex(@"^\s*[❯>]\s+(\S.*)$")] private static partial Regex Choice();
    [GeneratedRegex(@"\besc\s+(?:to\s+)?(?:close|cancel)\b", RegexOptions.IgnoreCase)] private static partial Regex Closes();
    [GeneratedRegex("Quota limit reached|Out of AI credits|Upgrade to keep going")] private static partial Regex GeminiLimit();
    // Claude Code writes it in the rule over a tall prompt, Gemini's client in its first row.
    [GeneratedRegex(@"^(?:─+|>)\s*↑ (\d+) more\b")] private static partial Regex Above();
    [GeneratedRegex(@"^(?:─+|\s*)\s*↓ \d+ more\b")] private static partial Regex Beneath();
    [GeneratedRegex(@"\btab\s+(?:to\s+)?complete\b", RegexOptions.IgnoreCase)] private static partial Regex Completes();
    [GeneratedRegex(@"\bresets?\s+(?:(?:at|on)\s+)?(?:(?<month>Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\s+(?<day>\d{1,2})(?:,|\s+at)?\s+)?(?<hour>\d{1,2})(?::(?<minute>\d\d))?\s*(?<half>am|pm)\b(?:\s*\((?<zone>[A-Za-z_]+(?:/[A-Za-z_]+)+|UTC)\))?", RegexOptions.IgnoreCase)]
    private static partial Regex Resets();

    const int OldRule = 60;

    /// <param name="command">The slash command that was typed: the list its client completes it from is no menu.</param>
    public static Look Of(string snapshot, int rows, bool gemini = false, string? command = null)
    {
        var lines = Shown(snapshot, rows);
        if (PromptIn(lines, gemini) is var (top, end, mark))
        {
            var below = lines.Skip(end + 1).Where(l => !PromptScreen.IsRule(l)).Select(Plain).Where(l => l.Trim().Length > 0).ToList();
            if (gemini && below.Exists(l => GeminiLimit().IsMatch(l)) && below.Exists(l => Closes().IsMatch(l))) return new(Standing.LimitMenu, "");
            var survey = gemini && SurveyAbove(lines, top);
            if (gemini && SurveyIn(below) is var (from, to))
            {
                survey = true;
                below.RemoveRange(from, to - from);
            }
            below.RemoveAll(l => l.TrimStart()[0] is '●' or '○');
            // Claude Code indents all it writes below its prompt.
            if (!gemini && below.Exists(l => !char.IsWhiteSpace(l[0])) || below.Exists(TakesKeys) && !(command is not null && Completion(below, command))) return new(Standing.Other, "");
            var inside = lines.GetRange(top + 1, end - top - 1);
            if (mark.Success)
            {
                var written = Written(gemini ? inside[1..] : inside, gemini);
                var beneath = Beneath().IsMatch(Plain(lines[end])) || Beneath().IsMatch(Plain(inside[^1]));
                return new(Standing.Cropped, beneath ? "" : written, (int)Math.Min(1_000_000, long.Parse(mark.Groups[1].Value, CultureInfo.InvariantCulture) * PromptScreen.Cells(lines[end]).Count), Survey: survey);
            }
            return new(Standing.Prompt, (PromptScreen.Cells(lines[top + 1])[0].Char == '!' ? "!" : "") + Written(inside, gemini), Stashed: top > 0 && Plain(lines[top - 1]).Contains("draft stashed", StringComparison.Ordinal), Survey: survey);
        }
        // Claude Code's own menu after a limit takes the place of its prompt.
        var all = lines.Select(Plain).ToList();
        if (!gemini && all.Exists(l => l.Contains("Stop and wait for limit to reset", StringComparison.Ordinal)) && all.Exists(l => Closes().IsMatch(l))) return new(Standing.LimitMenu, "");
        return new(all.Exists(TakesKeys) ? Standing.Other : Standing.Unknown, "");
    }

    /// <summary>The rules over and under the prompt, and the client's word that it shows only a part of it.</summary>
    static (int Top, int End, Match Above)? PromptIn(List<string> lines, bool gemini)
    {
        var rules = Enumerable.Range(0, lines.Count).Where(n => PromptScreen.IsRule(lines[n])).ToList();
        // Gemini's client also rules off the messages above, 60 wide: those are no prompt.
        if (gemini && lines.Exists(l => PromptScreen.Cells(l).Count > OldRule)) rules.RemoveAll(n => PromptScreen.Cells(lines[n]).Count <= OldRule);
        // Claude Code's prompt has the lowest two rules; Gemini's client rules off its running tasks below.
        for (var n = rules.Count - 2; n >= (gemini ? 0 : Math.Max(0, rules.Count - 2)); n--)
        {
            var (top, end) = (rules[n], rules[n + 1]);
            if (end == top + 1) continue;
            var (first, mark) = (PromptScreen.Cells(lines[top + 1]), Above().Match(Plain(lines[gemini ? top + 1 : top])));
            if (!(mark.Success && !gemini) && (first.Count == 0 || first[0].Char is not ('❯' or '>') && (gemini || first[0].Char != '!') || first.Count > 1 && !char.IsWhiteSpace(first[1].Char))) continue;
            return (top, end, mark);
        }
        return null;
    }

    static bool TakesKeys(string line) => Menu().IsMatch(line) || Choice().IsMatch(line);

    /// <summary>Whether what stands below the prompt is the list that completes <paramref name="command"/>, with just that chosen: Enter takes
    /// what is chosen there.</summary>
    static bool Completion(List<string> below, string command)
    {
        var parts = command.Trim().Split(' ', 2, StringSplitOptions.TrimEntries);
        var chosen = below.Select(l => Choice().Match(l)).Where(m => m.Success).ToList();
        return chosen.Count == 1 && Regex.Split(chosen[0].Groups[1].Value, @"\s{2,}").Contains(parts[^1], StringComparer.OrdinalIgnoreCase)
            && !below.Exists(l => Menu().IsMatch(l) && !Completes().IsMatch(l) && !l.TrimStart('❯', '>', ' ').StartsWith('/'));
    }

    /// <summary>When the limit resets whose menu the screen shows, if it tells; the client writes the time of day in this computer's zone, or names another.</summary>
    public static DateTimeOffset? ResetOn(string snapshot, int rows, DateTimeOffset now)
    {
        foreach (var line in Enumerable.Reverse(Shown(snapshot, rows)))
        {
            if (Resets().Match(Plain(line)) is not { Success: true } m) continue;
            var (hour, minute) = (int.Parse(m.Groups["hour"].Value, CultureInfo.InvariantCulture), m.Groups["minute"].Success ? int.Parse(m.Groups["minute"].Value, CultureInfo.InvariantCulture) : 0);
            if (hour is < 1 or > 12 || minute > 59) continue;
            hour = hour % 12 + (m.Groups["half"].Value.Equals("pm", StringComparison.OrdinalIgnoreCase) ? 12 : 0);
            var zone = m.Groups["zone"].Success && TimeZoneInfo.TryFindSystemTimeZoneById(m.Groups["zone"].Value, out var named) ? named : TimeZoneInfo.Local;
            var today = TimeZoneInfo.ConvertTime(now, zone).Date;
            var day = today;
            if (m.Groups["month"].Success)
            {
                if (!DateTime.TryParseExact($"{today.Year} {m.Groups["month"].Value} {m.Groups["day"].Value}", "yyyy MMM d", CultureInfo.InvariantCulture, DateTimeStyles.None, out day)) continue;
                if (day < today.AddDays(-1)) day = day.AddYears(1);
            }
            var at = day.AddHours(hour).AddMinutes(minute);
            var reset = new DateTimeOffset(at, zone.GetUtcOffset(at));
            // A time of day that has just passed is this one: the menu can be older than its reset.
            return !m.Groups["month"].Success && now - reset > TimeSpan.FromHours(12) ? reset.AddDays(1) : reset;
        }
        return null;
    }

    static List<string> Shown(string snapshot, int rows)
    {
        var lines = snapshot.Split("\r\n");
        return [.. lines.Skip(Math.Max(0, lines.Length - rows))];
    }

    static string Plain(string line) => string.Concat(PromptScreen.Cells(line).Select(c => c.Char)).TrimEnd();

    static string Written(List<string> rows, bool gemini)
    {
        var cells = rows.SelectMany(r => PromptScreen.Cells(r).Skip(2)).ToList();
        var written = cells.Where(c => !char.IsWhiteSpace(c.Char)).ToList();
        // Claude Code's placeholder or suggestion: dim, its first character under the cursor. Gemini's client writes a hint in a new
        // thread's prompt in grey, as it never does what is typed.
        if (gemini ? written.TrueForAll(c => c.Grey) : written.Count > 1 && (written[0] is { Inverse: true } or { Dim: true }) && written.Skip(1).All(c => c.Dim)) return "";
        return string.Concat(cells.Select(c => c.Char)).Trim();
    }
}
