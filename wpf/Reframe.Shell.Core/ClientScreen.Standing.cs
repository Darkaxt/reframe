using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>A screen that is not simply the client's prompt: what of it is told in the log (#1120), and the one question of Gemini's client that
/// holds nothing up.</summary>
public static partial class ClientScreen
{
    /// <summary>What a client shows instead of its prompt, or below it.</summary>
    /// <param name="Lines">The lines that decide it, for the log: without a text of the prompt, with e-mail addresses and long tokens masked.</param>
    /// <param name="HoldsText">The prompt is seen to hold a text, or one was put away: it would be lost with the client.</param>
    public sealed record Stand(IReadOnlyList<string> Lines, bool HoldsText);

    /// <summary>How many lines of a screen the log gets at most.</summary>
    public const int LoggedLines = 20;
    const string Hidden = "> (a text; not written here)";

    [GeneratedRegex(@"[^\s@<>""']+@[^\s@<>""']+\.\w+")] private static partial Regex Mail();
    [GeneratedRegex(@"[\w\-+/=.~%]{24,}")] private static partial Regex Token();
    [GeneratedRegex(@"How.s\s+the\s+CLI\s+experience\s+so\s+far", RegexOptions.IgnoreCase)] private static partial Regex Survey();
    [GeneratedRegex(@"^[^\p{L}\d]+")] private static partial Regex Ornament();
    [GeneratedRegex(@"^(?:so|far|help|us|improve)\b", RegexOptions.IgnoreCase)] private static partial Regex SurveyGoesOn();
    [GeneratedRegex(@"\bimprove\W+\d", RegexOptions.IgnoreCase)] private static partial Regex AnswersBeside();
    [GeneratedRegex(@"^\d\b")] private static partial Regex Answer();
    [GeneratedRegex(@"\b(?:dismiss|skip|rate)\b", RegexOptions.IgnoreCase)] private static partial Regex SurveyKeys();

    /// <summary>What the log gets of a screen: the rows from the prompt's upper rule down, or the last rows when it shows no prompt.</summary>
    public static Stand StandOf(string snapshot, int rows, bool gemini = false)
    {
        var lines = Shown(snapshot, rows);
        var told = new List<string>();
        var holds = lines.Exists(l => Plain(l).Contains("draft stashed", StringComparison.Ordinal));
        if (PromptIn(lines, gemini) is var (top, end, mark))
        {
            var text = mark.Success || PromptScreen.Cells(lines[top + 1])[0].Char == '!' || Written(lines.GetRange(top + 1, end - top - 1), gemini).Length > 0;
            holds |= text;
            told.AddRange([Plain(lines[top]), text ? Hidden : ">", .. lines.Skip(end).Select(Plain)]);
            return new([.. told.Where(l => l.Trim().Length > 0).Take(LoggedLines).Select(Masked)], holds);
        }
        // A prompt whose lower rule is covered: what stands behind its mark, up to the next rule or blank row, can be the user's.
        var hiding = false;
        for (var n = 0; n < lines.Count; n++)
        {
            var (cells, line, rule) = (PromptScreen.Cells(lines[n]), Plain(lines[n]), PromptScreen.IsRule(lines[n]));
            if (n > 0 && PromptScreen.IsRule(lines[n - 1]) && cells.Count > 1 && cells[0].Char is '❯' or '>' && char.IsWhiteSpace(cells[1].Char) && line.Length > 1)
            {
                hiding = true;
                // Gemini's client rules off the messages above too, narrower: those were sent.
                holds |= !gemini || PromptScreen.Cells(lines[n - 1]).Count > OldRule;
                told.Add(Hidden);
            }
            else if (!(hiding &= !rule && line.Length > 0)) told.Add(line);
        }
        return new([.. told.Where(l => l.Trim().Length > 0).TakeLast(LoggedLines).Select(Masked)], holds);
    }

    static string Masked(string line) => Token().Replace(Mail().Replace(line, "(e-mail)"), "(long token)");

    /// <summary>The survey of Gemini's client (1.6.5), "How's the CLI experience so far? Help us improve:" with numbered answers: from its first line to
    /// behind its last; null when it is not there. A paste dismisses it without a rating and goes in the prompt. Only its sentence is known, so its
    /// layout is left open: wrapped, framed, marked, the answers below each other or in a row, a line that names its keys.</summary>
    static (int From, int To)? SurveyIn(List<string> lines)
    {
        (int, int)? found = null;
        for (var from = 0; from < lines.Count; from++)
        {
            if (!lines[from].Contains("How", StringComparison.OrdinalIgnoreCase)) continue;
            var (text, to) = (Bare(lines[from]), from + 1);
            while (!Survey().IsMatch(text) && to < Math.Min(lines.Count, from + 4)) text += " " + Bare(lines[to++]);
            if (!Survey().IsMatch(text)) continue;
            var answers = 0;
            for (; to < lines.Count; to++)
            {
                var line = Bare(lines[to]);
                if (Answer().IsMatch(line)) answers++;
                else if (line.Length > 0 && !(answers == 0 && SurveyGoesOn().IsMatch(line)) && !(answers > 0 && SurveyKeys().IsMatch(line))) break;
                text += " " + line;
            }
            if (answers > 0 || AnswersBeside().IsMatch(text)) found = (from, to);
        }
        return found;

        static string Bare(string line) => Ornament().Replace(line, "").TrimEnd(' ', '│', '|');
    }

    /// <summary>Whether the survey stands right above the prompt. Further up it is a conversation that tells of it.</summary>
    static bool SurveyAbove(List<string> lines, int top)
    {
        var above = lines.Take(top).Where(l => !PromptScreen.IsRule(l)).Select(Plain).Where(l => l.Trim().Length > 0).TakeLast(LoggedLines).ToList();
        return SurveyIn(above) is var (_, to) && to == above.Count;
    }
}
