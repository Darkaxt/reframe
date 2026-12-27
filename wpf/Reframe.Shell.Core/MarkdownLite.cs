using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>A block of Markdown. Blocks that hold others (quotes, lists, folds) have them as Blocks.</summary>
public abstract record MdBlock;

public sealed record MdParagraph(IReadOnlyList<MdSpan> Spans) : MdBlock;

public sealed record MdHeading(int Level, IReadOnlyList<MdSpan> Spans) : MdBlock;

/// <summary>A code block: its text without the last line break, the fence's info line, and whether the fence was closed.</summary>
public sealed record MdCode(string Text, string Info, bool Closed) : MdBlock;

public enum MdAlign { None, Left, Center, Right }

/// <summary>A table: each cell's Markdown, the header row first, the columns' alignment, and whether HTML tags count in it.</summary>
public sealed record MdTable(IReadOnlyList<IReadOnlyList<string>> Rows, IReadOnlyList<MdAlign> Align, bool Html = true) : MdBlock;

/// <summary>A quote. Alert is "Note", "Tip", "Important", "Warning" or "Caution" for GitHub's alerts.</summary>
public sealed record MdQuote(IReadOnlyList<MdBlock> Blocks, string? Alert = null) : MdBlock;

/// <summary>One item; Done is null when it is not a task.</summary>
public sealed record MdItem(IReadOnlyList<MdBlock> Blocks, bool? Done = null);

/// <summary>A list: bullets when Start is null, else numbers counting up from it.</summary>
public sealed record MdList(int? Start, IReadOnlyList<MdItem> Items) : MdBlock;

public sealed record MdRule : MdBlock;

/// <summary>An HTML &lt;details&gt;: its summary and what it folds.</summary>
public sealed record MdDetails(IReadOnlyList<MdSpan> Summary, IReadOnlyList<MdBlock> Blocks) : MdBlock;

/// <summary>The Markdown agents write, in the shape t3code's chat shows it (github.com/pingdotgg/t3code, ChatMarkdown.tsx;
/// CommonMark with GitHub's tables, tasks, alerts and strikethrough). Text it does not know stays text, an unfinished block
/// is shown as far as it goes, and blocks nested deeper than <see cref="MaxDepth"/> stay plain.</summary>
public static partial class MarkdownLite
{
    public const int MaxDepth = 32;

    [GeneratedRegex(@"^(`{3,}|~{3,})\s*(.*?)\s*$")] private static partial Regex Fence();
    [GeneratedRegex(@"^(#{1,6})(?:[ \t]+(.*?))?(?:[ \t]+#+)?[ \t]*$")] private static partial Regex Atx();
    [GeneratedRegex(@"^(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$")] private static partial Regex RuleLine();
    [GeneratedRegex(@"^([-*+]|[0-9]{1,9}[.)])(?:([ \t]+)(.*)|)$")] private static partial Regex Marker();
    [GeneratedRegex(@"^\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*$")] private static partial Regex Separator();
    [GeneratedRegex(@"^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*$", RegexOptions.IgnoreCase)] private static partial Regex AlertLine();
    [GeneratedRegex(@"^\[([ xX])\][ \t]+(.*)$")] private static partial Regex TaskLine();
    [GeneratedRegex(@"<details(?:\s[^>]*)?>|</details\s*>", RegexOptions.IgnoreCase)] private static partial Regex DetailsTag();
    [GeneratedRegex(@"^\s*<summary(?:\s[^>]*)?>(.*?)</summary\s*>", RegexOptions.IgnoreCase | RegexOptions.Singleline)] private static partial Regex SummaryTag();

    /// <summary>Set while a text is read whose HTML tags are text: a message you wrote.</summary>
    [ThreadStatic] static bool tagsAreText;

    public static List<MdBlock> Parse(string text, bool html = true)
    {
        tagsAreText = !html;
        try
        {
            return Blocks([.. text.Replace("\r\n", "\n").Replace('\r', '\n').Split('\n')], 0);
        }
        finally
        {
            tagsAreText = false;
        }
    }

    /// <summary>How far in the line's text starts, with tab stops of four, and after how many characters.</summary>
    static (int Columns, int Chars) Lead(string line)
    {
        var (at, width) = (0, 0);
        for (; at < line.Length && line[at] is ' ' or '\t'; at++) width += line[at] == '\t' ? 4 - width % 4 : 1;
        return (width, at);
    }

    static int Indent(string line) => Lead(line).Columns;

    /// <summary>The line without so many columns of its indent. A tab it cuts through becomes the blanks that are left of it;
    /// every other one stays, as code needs them.</summary>
    static string Unindented(string line, int by)
    {
        var (at, width) = (0, 0);
        for (; width < by && at < line.Length && line[at] is ' ' or '\t'; at++) width += line[at] == '\t' ? 4 - width % 4 : 1;
        return width > by ? new string(' ', width - by) + line[at..] : line[at..];
    }

    /// <summary>Nothing but spaces and tabs. A no-break space is text.</summary>
    static bool Blank(string line) => Lead(line).Chars == line.Length;

    static List<MdBlock> Blocks(List<string> lines, int depth)
    {
        var blocks = new List<MdBlock>();
        var paragraph = new List<string>();
        void Flush()
        {
            if (paragraph.Count > 0) blocks.Add(new MdParagraph(Spans(string.Join("\n", paragraph))));
            paragraph.Clear();
        }
        if (depth > MaxDepth)
        {
            paragraph.AddRange(lines);
            Flush();
            return blocks;
        }
        for (var i = 0; i < lines.Count;)
        {
            var line = lines[i];
            var (indent, chars) = Lead(line);
            var t = line[chars..];
            if (t.Length == 0)
            {
                Flush();
                i++;
            }
            else if (FenceOf(t) is { } fence)
            {
                Flush();
                var code = new List<string>();
                var closed = false;
                for (i++; i < lines.Count && !closed; i++)
                    if (Closes(lines[i], fence.Mark)) closed = true;
                    else code.Add(Unindented(lines[i], indent));
                blocks.Add(new MdCode(string.Join("\n", code), fence.Info, closed));
            }
            else if (paragraph.Count == 0 && indent >= 4)
            {
                var code = new List<string>();
                for (; i < lines.Count && (Indent(lines[i]) >= 4 || Blank(lines[i])); i++) code.Add(Unindented(lines[i], 4));
                while (Blank(code[^1])) code.RemoveAt(code.Count - 1);
                blocks.Add(new MdCode(string.Join("\n", code), "", true));
            }
            else if (paragraph.Count > 0 && indent < 4 && t.TrimEnd() is { Length: > 0 } under && (under.All(c => c == '=') || under.All(c => c == '-')))
            {
                blocks.Add(new MdHeading(under[0] == '=' ? 1 : 2, Spans(string.Join("\n", paragraph))));
                paragraph.Clear();
                i++;
            }
            else if (RuleLine().IsMatch(t))
            {
                Flush();
                blocks.Add(new MdRule());
                i++;
            }
            else if (Atx().Match(t) is { Success: true } heading)
            {
                Flush();
                blocks.Add(new MdHeading(heading.Groups[1].Length, Spans(heading.Groups[2].Value.Trim())));
                i++;
            }
            else if (t[0] == '>')
            {
                Flush();
                blocks.Add(Quote(lines, ref i, depth));
            }
            else if (ItemOf(line, paragraph.Count > 0) is { } item)
            {
                Flush();
                blocks.Add(ListOf(lines, ref i, item, depth));
            }
            else if (t.Contains('|') && i + 1 < lines.Count && Columns(t, lines[i + 1]) is { } align)
            {
                Flush();
                var rows = new List<IReadOnlyList<string>> { CellsOf(t) };
                for (i += 2; i < lines.Count && lines[i].Contains('|') && !Blank(lines[i]); i++) rows.Add(CellsOf(lines[i]));
                blocks.Add(new MdTable(rows, align, !tagsAreText));
            }
            else if (!tagsAreText && DetailsTag().Match(t) is { Success: true, Index: 0 } tag && tag.Value[1] != '/')
            {
                Flush();
                blocks.Add(Details(lines, ref i, tag.Length + chars, depth));
            }
            else
            {
                paragraph.Add(t);
                i++;
            }
        }
        Flush();
        return blocks;
    }

    // ---------- fences ----------

    static (string Mark, string Info)? FenceOf(string t)
    {
        if (t.Length == 0 || t[0] is not ('`' or '~') || Fence().Match(t) is not { Success: true } m) return null;
        // `code` in a line of its own is not a fence.
        return t[0] == '`' && m.Groups[2].Value.Contains('`') ? null : (m.Groups[1].Value, m.Groups[2].Value);
    }

    static bool Closes(string line, string mark)
    {
        var t = line.Trim();
        return t.Length >= mark.Length && t.All(c => c == mark[0]);
    }

    // ---------- quotes ----------

    static MdQuote Quote(List<string> lines, ref int i, int depth)
    {
        var inner = new List<string>();
        for (; i < lines.Count; i++)
        {
            var t = lines[i].TrimStart();
            if (t.StartsWith('>'))
                // The mark takes one blank; of a tab two are left.
                inner.Add(t.Length < 2 ? "" : t[1] == ' ' ? t[2..] : t[1] == '\t' ? "  " + t[2..] : t[1..]);
            // A line that goes on with the quote's paragraph without its mark.
            else if (t.Length > 0 && !Blank(inner[^1]) && !Starts(lines[i]) && !Starts(inner[^1])) inner.Add(t);
            else break;
        }
        var alert = AlertLine().Match(inner[0].Trim());
        if (!alert.Success) return new MdQuote(Blocks(inner, depth + 1));
        inner.RemoveAt(0);
        var name = alert.Groups[1].Value;
        return new MdQuote(Blocks(inner, depth + 1), char.ToUpperInvariant(name[0]) + name[1..].ToLowerInvariant());
    }

    /// <summary>Whether the line starts a block of its own rather than going on with a paragraph.</summary>
    static bool Starts(string line)
    {
        var t = line.TrimStart();
        return t.Length > 0 && (t[0] == '>' || FenceOf(t) is not null || RuleLine().IsMatch(t) || Atx().IsMatch(t) || ItemOf(line, true) is not null);
    }

    // ---------- lists ----------

    /// <summary>A list item's line: where its mark is, where its content starts, the kind of list, its number, its text.</summary>
    readonly record struct ItemLine(int Indent, int Content, char Kind, int Number, string Text);

    static ItemLine? ItemOf(string line, bool inParagraph)
    {
        var (indent, chars) = Lead(line);
        if (chars == line.Length || line[chars] is not ('-' or '*' or '+') && !char.IsAsciiDigit(line[chars])) return null;
        var t = line[chars..];
        if (Marker().Match(t) is not { Success: true } m || RuleLine().IsMatch(t)) return null;
        var mark = m.Groups[1].Value;
        var text = m.Groups[3].Value;
        var number = char.IsAsciiDigit(mark[0]) ? int.Parse(mark[..^1]) : -1;
        // "In\n1999. It was" is prose; an empty item does not break a paragraph either.
        if (inParagraph && (text.Length == 0 || number > 1)) return null;
        var end = indent + mark.Length;
        var wide = 0;
        foreach (var c in m.Groups[2].Value) wide += c == '\t' ? 4 - (end + wide) % 4 : 1;
        var gap = text.Length == 0 || wide > 4 ? 1 : wide;
        return new ItemLine(indent, end + gap, mark[^1], number, new string(' ', text.Length == 0 ? 0 : wide - gap) + text);
    }

    static MdList ListOf(List<string> lines, ref int i, ItemLine first, int depth)
    {
        var items = new List<MdItem>();
        for (var item = first; ;)
        {
            var inner = new List<string> { item.Text };
            var strip = item.Content;
            string? fence = FenceOf(item.Text.TrimStart())?.Mark;
            ItemLine? next = null;
            for (i++; i < lines.Count; i++)
            {
                var line = lines[i];
                if (Blank(line))
                {
                    inner.Add("");
                    continue;
                }
                var indent = Indent(line);
                if (fence is not null)
                {
                    if (Closes(line, fence)) fence = null;
                    inner.Add(Unindented(line, strip));
                    continue;
                }
                if (indent < item.Content)
                {
                    var found = ItemOf(line, false);
                    // Agents often indent a nested list by two under "1. ": more than the mark's own place is nested.
                    if (found is { } sibling && indent <= item.Indent + 1)
                    {
                        if (sibling.Kind == first.Kind) next = sibling;
                        break;
                    }
                    if (found is not null) strip = Math.Min(strip, indent);
                    else if (inner[^1].Length == 0 || Starts(line)) break;
                }
                var added = Unindented(line, strip);
                inner.Add(added);
                fence = FenceOf(added.TrimStart())?.Mark;
            }
            while (inner.Count > 1 && inner[^1].Length == 0) inner.RemoveAt(inner.Count - 1);
            bool? done = null;
            if (TaskLine().Match(inner[0]) is { Success: true } task)
            {
                done = task.Groups[1].Value != " ";
                inner[0] = task.Groups[2].Value;
            }
            items.Add(new MdItem(Blocks(inner, depth + 1), done));
            if (next is not { } following) break;
            item = following;
        }
        return new MdList(first.Number < 0 ? null : first.Number, items);
    }

    // ---------- tables ----------

    /// <summary>The alignment of each column when <paramref name="line"/> is the line under a table's header; else null.</summary>
    static List<MdAlign>? Columns(string header, string line)
    {
        var t = line.Trim();
        if (t.Length == 0 || !t.Contains('|') || !t.Contains('-') || !Separator().IsMatch(t)) return null;
        var align = CellsOf(t).Select(c => (c.StartsWith(':'), c.EndsWith(':')) switch
        {
            (true, true) => MdAlign.Center,
            (true, false) => MdAlign.Left,
            (false, true) => MdAlign.Right,
            _ => MdAlign.None,
        }).ToList();
        return align.Count == CellsOf(header).Count ? align : null;
    }

    static List<string> CellsOf(string line)
    {
        var t = line.Trim();
        var cells = new List<string>();
        var cell = new System.Text.StringBuilder();
        for (var i = t.StartsWith('|') ? 1 : 0; i < t.Length; i++)
        {
            if (t[i] == '\\' && i + 1 < t.Length && t[i + 1] == '|')
            {
                cell.Append('|');
                i++;
            }
            else if (t[i] == '|')
            {
                cells.Add(cell.ToString().Trim());
                cell.Clear();
                if (i == t.Length - 1) return cells;
            }
            else cell.Append(t[i]);
        }
        cells.Add(cell.ToString().Trim());
        return cells;
    }

    // ---------- <details> ----------

    static MdDetails Details(List<string> lines, ref int i, int skip, int depth)
    {
        var inner = new List<string>();
        var level = 1;
        string? fence = null;
        for (var line = lines[i][skip..]; ; line = lines[i])
        {
            var t = line.TrimStart();
            if (fence is not null)
            {
                if (Closes(line, fence)) fence = null;
            }
            else if (t.Length > 0 && FenceOf(t) is { } opened) fence = opened.Mark;
            else
            {
                var end = -1;
                foreach (Match tag in DetailsTag().Matches(line))
                    if ((level += tag.Value[1] == '/' ? -1 : 1) == 0)
                    {
                        end = tag.Index;
                        // What follows the end on its line is shown after the fold.
                        lines[i] = line[(tag.Index + tag.Length)..];
                        break;
                    }
                if (end >= 0)
                {
                    inner.Add(line[..end]);
                    if (Blank(lines[i])) i++;
                    break;
                }
            }
            inner.Add(line);
            if (++i >= lines.Count) break;
        }
        var text = string.Join("\n", inner);
        var summary = SummaryTag().Match(text);
        if (summary.Success) text = text[summary.Length..];
        return new MdDetails(summary.Success ? Spans(summary.Groups[1].Value.Trim()) : [new MdSpan("Details")], Blocks([.. text.Split('\n')], depth + 1));
    }
}
