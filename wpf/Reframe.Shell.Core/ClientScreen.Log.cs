using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What the log gets of a screen that is not the client's prompt (#1120). Only rows that cannot belong to a prompt: what is in doubt is left
/// out, so that no text of the user's has to be recognised to stay out of it.</summary>
public static partial class ClientScreen
{
    const int LoggedRows = 8, LoggedCells = 60;

    /// <summary>A row that can be the first one of a prompt, also in a frame.</summary>
    [GeneratedRegex(@"^[\s│|]*[>❯!]")] private static partial Regex MayBePrompt();
    [GeneratedRegex(@"\S{12,}")] private static partial Regex LongRun();
    [GeneratedRegex(@"^[^\p{L}\d]*(?:\p{Lu}?\p{Ll}+|\p{Lu}+)?[.,;:!?)""'…│]*$")] private static partial Regex PlainWord();

    /// <summary>Whether a row may hold an address or a long value, or a part of one that a client broke over two rows (#1142).</summary>
    static bool MayBePrivate(string row) => row.Contains('@') || LongRun().Matches(row).Any(m => !PlainWord().IsMatch(m.Value));

    /// <summary>The rows below the prompt; without a prompt the last ones before anything that can be one, and behind the last rule, as what stands over
    /// a rule can be the end of a tall prompt. A row with an address or a long value is left out with those beside it.</summary>
    /// <param name="look">What <see cref="Of"/> says of the same screen.</param>
    public static List<string> LogRows(string snapshot, int rows, Look look)
    {
        var shown = Shown(snapshot, rows);
        var plain = shown.ConvertAll(Plain);
        int from = look.Below, to = shown.Count;
        if (from > 0)
        {
            // Another prompt under it: what was taken for the prompt may be none.
            for (var n = from; n < to; n++)
                if (PromptScreen.IsRule(shown[n - 1]) && MayBePrompt().IsMatch(plain[n])) to = n;
        }
        else
        {
            if (plain.FindIndex(l => MayBePrompt().IsMatch(l) || Above().IsMatch(l)) is var first and >= 0) to = first;
            from = shown.FindLastIndex(Math.Max(0, to - 1), PromptScreen.IsRule) + 1;
        }
        var told = Enumerable.Range(from, Math.Max(0, to - from)).Where(n => plain[n].Trim().Length > 0 && !PromptScreen.IsRule(shown[n])).Select(n => plain[n]).ToList();
        bool Hides(int n) => n >= 0 && n < told.Count && MayBePrivate(told[n]);
        var kept = told.Where((_, n) => !Hides(n - 1) && !Hides(n) && !Hides(n + 1)).Select(l => l.Length > LoggedCells ? l[..LoggedCells] : l);
        return [.. look.Below > 0 ? kept.Take(LoggedRows) : kept.TakeLast(LoggedRows)];
    }
}
