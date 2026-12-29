using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Where a thread's client stands: at its prompt, at the menu it shows after a refusal for a usage limit, or at anything
/// else (a dialog, a question, another menu, a screen that is not known).</summary>
public enum Standing { Prompt, LimitMenu, Other }

/// <summary>
/// Reads off a thread's screen whether what is typed now goes in its prompt. Gemini's client keeps its prompt on the screen, and
/// empty, above a menu that takes the keys: after a refusal for the limit "Upgrade your plan" is chosen there, and Enter opens the
/// page in the browser (#924). So what stands below the prompt counts too.
/// </summary>
public static partial class ClientScreen
{
    /// <param name="Text">What stands in the prompt, without a suggestion.</param>
    public readonly record struct Look(Standing At, string Text);

    [GeneratedRegex(@"\b(?:enter|return)\s+(?:to\s+)?(?:select|confirm|submit|continue|choose)\b|\besc\s+(?:to\s+)?(?:close|cancel|exit|dismiss|go back)\b|^\s*Keyboard:|^Antigravity CLI\s{2}", RegexOptions.IgnoreCase)]
    private static partial Regex Menu();
    [GeneratedRegex(@"^\s*[❯>]\s+\S")] private static partial Regex Choice();
    [GeneratedRegex(@"\besc\s+(?:to\s+)?(?:close|cancel)\b", RegexOptions.IgnoreCase)] private static partial Regex Closes();
    [GeneratedRegex("Quota limit reached|Out of AI credits|Upgrade to keep going")] private static partial Regex GeminiLimit();

    const int OldRule = 60;

    /// <param name="command">A slash command was typed: the client lists commands below its prompt, which is no menu.</param>
    public static Look Of(string snapshot, int rows, bool gemini = false, bool command = false)
    {
        var lines = Shown(snapshot, rows);
        var rules = Enumerable.Range(0, lines.Count).Where(n => PromptScreen.IsRule(lines[n])).ToList();
        // Gemini's client also rules off the messages above, 60 wide: those are no prompt.
        if (gemini && lines.Exists(l => PromptScreen.Cells(l).Count > OldRule)) rules.RemoveAll(n => PromptScreen.Cells(lines[n]).Count <= OldRule);
        for (var n = rules.Count - 2; n >= 0; n--)
        {
            var (top, end) = (rules[n], rules[n + 1]);
            var first = PromptScreen.Cells(end > top + 1 ? lines[top + 1] : "");
            if (first.Count == 0 || first[0].Char is not ('❯' or '>') || first.Count > 1 && !char.IsWhiteSpace(first[1].Char)) continue;
            var below = lines.Skip(end + 1).Where(l => !PromptScreen.IsRule(l)).Select(Plain).Where(l => l.Trim().Length > 0 && l.TrimStart()[0] is not ('●' or '○')).ToList();
            if (gemini && below.Exists(l => GeminiLimit().IsMatch(l)) && below.Exists(l => Closes().IsMatch(l))) return new(Standing.LimitMenu, "");
            // Claude Code indents all it writes below its prompt.
            if (!gemini && below.Exists(l => !char.IsWhiteSpace(l[0])) || !command && below.Exists(l => Menu().IsMatch(l) || Choice().IsMatch(l))) return new(Standing.Other, "");
            return new(Standing.Prompt, Written(lines.GetRange(top + 1, end - top - 1), gemini));
        }
        // Claude Code's own menu after a limit takes the place of its prompt.
        var all = lines.Select(Plain).ToList();
        return new(!gemini && all.Exists(l => l.Contains("Stop and wait for limit to reset", StringComparison.Ordinal)) && all.Exists(l => Closes().IsMatch(l)) ? Standing.LimitMenu : Standing.Other, "");
    }

    /// <summary>Whether the text ends right above a rule: a prompt so long that its beginning is off the screen.</summary>
    public static bool EndsWith(string snapshot, int rows, string text)
    {
        var (tail, shown) = (Squeezed(text), "");
        if (tail.Length < 12) return false;
        tail = tail[^Math.Min(24, tail.Length)..];
        foreach (var line in Shown(snapshot, rows))
        {
            if (!PromptScreen.IsRule(line)) shown += Squeezed(Plain(line));
            else if (shown.EndsWith(tail, StringComparison.Ordinal)) return true;
            else shown = "";
        }
        return false;
    }

    static List<string> Shown(string snapshot, int rows)
    {
        var lines = snapshot.Split("\r\n");
        return [.. lines.Skip(Math.Max(0, lines.Length - rows))];
    }

    static string Plain(string line) => string.Concat(PromptScreen.Cells(line).Select(c => c.Char)).TrimEnd();

    static string Squeezed(string text) => string.Concat(text.Where(c => !char.IsWhiteSpace(c)));

    static string Written(List<string> rows, bool gemini)
    {
        var cells = rows.SelectMany(r => PromptScreen.Cells(r).Skip(2)).ToList();
        var written = cells.Where(c => !char.IsWhiteSpace(c.Char)).ToList();
        // Claude Code's placeholder or suggestion: dim, its first character under the cursor. Gemini's client shows none.
        if (!gemini && written.Count > 1 && written[0] is { Inverse: true } or { Dim: true } && written.Skip(1).All(c => c.Dim)) return "";
        return string.Concat(cells.Select(c => c.Char)).Trim();
    }
}
