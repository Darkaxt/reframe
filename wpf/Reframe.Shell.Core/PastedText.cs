namespace Reframe.Shell.Core;

/// <summary>One piece of a user prompt: either text the user typed, or a block Claude Code wrapped in
/// <c>&lt;pasted_content id="..."&gt;…&lt;/pasted_content id="..."&gt;</c>.</summary>
public sealed record PastedPiece(string Text, bool IsPasted);

/// <summary>Splits and unwraps Claude Code's <c>&lt;pasted_content id="..."&gt;</c> blocks. Only a block whose closing tag
/// repeats the opening tag's non-empty id counts; anything else stays literal text, and blocks inside a block stay text.</summary>
public static class PastedText
{
    const string OpenPrefix = "<pasted_content id=\"";
    const string ClosePrefix = "</pasted_content id=\"";

    /// <summary>Splits <paramref name="text"/> into literal text pieces and pasted blocks, in order.</summary>
    public static IReadOnlyList<PastedPiece> Split(string text)
    {
        if (string.IsNullOrEmpty(text)) return [];
        if (!text.Contains(OpenPrefix, StringComparison.Ordinal)) return [new PastedPiece(text, false)];
        var pieces = new List<PastedPiece>();
        var literalStart = 0;
        var pos = 0;
        while (pos < text.Length)
        {
            var open = text.IndexOf(OpenPrefix, pos, StringComparison.Ordinal);
            if (open < 0) break;
            if (!TryMatch(text, open, out var bodyStart, out var bodyEnd, out var afterClose))
            {
                pos = open + OpenPrefix.Length;
                continue;
            }
            if (open > literalStart) pieces.Add(new PastedPiece(text[literalStart..open], false));
            pieces.Add(new PastedPiece(TrimOneNewline(text[bodyStart..bodyEnd]), true));
            literalStart = pos = afterClose;
        }
        if (literalStart < text.Length) pieces.Add(new PastedPiece(text[literalStart..], false));
        return pieces;
    }

    /// <summary>The text with all valid pasted-content wrappers removed (no tag or id left).</summary>
    public static string Plain(string text)
    {
        if (string.IsNullOrEmpty(text) || !text.Contains(OpenPrefix, StringComparison.Ordinal)) return text;
        var pieces = Split(text);
        if (pieces.Count == 1 && !pieces[0].IsPasted) return text;
        return string.Concat(pieces.Select(p => p.Text));
    }

    /// <summary>The text without the wrappers, each pasted block on lines of its own, as the client sets it apart from what stands beside it.</summary>
    public static string Apart(string text) => string.Join('\n', Split(text).Select(p => p.Text));

    /// <summary>If <paramref name="text"/> (ignoring outer whitespace) is a single pasted block, returns its inner text;
    /// otherwise returns <paramref name="text"/> unchanged.</summary>
    public static string UnwrapSingle(string text)
    {
        if (string.IsNullOrEmpty(text) || !text.Contains(OpenPrefix, StringComparison.Ordinal)) return text;
        var trimmed = text.Trim();
        if (!trimmed.StartsWith(OpenPrefix, StringComparison.Ordinal)) return text;
        if (!TryMatch(trimmed, 0, out var bodyStart, out var bodyEnd, out var afterClose) || afterClose != trimmed.Length)
            return text;
        return TrimOneNewline(trimmed[bodyStart..bodyEnd]);
    }

    /// <summary>Number of lines in <paramref name="text"/> (0 when empty).</summary>
    public static int LineCount(string text)
    {
        if (string.IsNullOrEmpty(text)) return 0;
        var lines = 1;
        for (var i = 0; i < text.Length; i++)
        {
            if (text[i] == '\r')
            {
                lines++;
                if (i + 1 < text.Length && text[i + 1] == '\n') i++;
            }
            else if (text[i] == '\n') lines++;
        }
        return lines;
    }

    static bool TryMatch(string text, int open, out int bodyStart, out int bodyEnd, out int afterClose)
    {
        bodyStart = bodyEnd = afterClose = 0;
        var idStart = open + OpenPrefix.Length;
        var idEnd = text.IndexOf("\">", idStart, StringComparison.Ordinal);
        if (idEnd <= idStart) return false;
        var id = text.AsSpan(idStart, idEnd - idStart);
        foreach (var c in id)
            if (c is '"' or '>' or '<' or '\r' or '\n') return false;
        var closeTag = ClosePrefix + id.ToString() + "\">";
        bodyStart = idEnd + 2;
        bodyEnd = text.IndexOf(closeTag, bodyStart, StringComparison.Ordinal);
        if (bodyEnd < 0) return false;
        afterClose = bodyEnd + closeTag.Length;
        return true;
    }

    static string TrimOneNewline(string body)
    {
        var start = 0;
        var end = body.Length;
        if (start < end && body[start] == '\r') start++;
        if (start < end && body[start] == '\n') start++;
        if (end > start && body[end - 1] == '\n') end--;
        if (end > start && body[end - 1] == '\r') end--;
        return start == 0 && end == body.Length ? body : body[start..end];
    }
}
