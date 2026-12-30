using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What the log gets of a screen that is not the client's prompt (#1120): rows only from below a complete prompt, where no text of the
/// user's stands.</summary>
public static partial class ClientScreen
{
    const int LoggedRows = 8, LoggedCells = 60;

    /// <summary>A row that can be the first one of a prompt, also in a frame.</summary>
    [GeneratedRegex(@"^[\s│|]*[>❯!]")] private static partial Regex MayBePrompt();
    /// <summary>What may be an address or a long value, or a part of one that a client broke over two rows (#1142).</summary>
    [GeneratedRegex(@"@|\S{12,}")] private static partial Regex MayBePrivate();

    /// <param name="look">What <see cref="Of"/> says of the same screen.</param>
    public static List<string> LogLines(string snapshot, int rows, Look look)
    {
        var shown = Shown(snapshot, rows);
        var plain = shown.ConvertAll(Plain);
        if (look.Below == 0) return [$"no prompt was found; {plain.Count(l => l.Trim().Length > 0)} rows are shown"];
        // Another prompt under it: what was taken for the prompt may be none.
        var end = Enumerable.Range(look.Below, shown.Count - look.Below).FirstOrDefault(n => PromptScreen.IsRule(shown[n - 1]) && MayBePrompt().IsMatch(plain[n]), shown.Count);
        var told = Enumerable.Range(look.Below, end - look.Below).Where(n => plain[n].Trim().Length > 0 && !PromptScreen.IsRule(shown[n])).Select(n => plain[n]).ToList();
        bool Hides(int n) => n >= 0 && n < told.Count && MayBePrivate().IsMatch(told[n]);
        var kept = told.Where((_, n) => !Hides(n - 1) && !Hides(n) && !Hides(n + 1)).Take(LoggedRows);
        return ["another screen stands below its prompt", .. kept.Select(l => "| " + (l.Length > LoggedCells ? l[..LoggedCells] : l))];
    }
}
