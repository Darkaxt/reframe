using System.Net;
using System.Text;

namespace Reframe.Shell.Core;

/// <summary>A table of an answer as text for the clipboard.</summary>
public static class MarkdownTable
{
    /// <summary>A cell as it reads, without its marks.</summary>
    public static string Plain(MdTable table, string cell) => string.Concat(MarkdownLite.Spans(cell, table.Html).Select(s => s.Text));

    static int Columns(MdTable table) => table.Rows.Max(r => r.Count);

    static IEnumerable<string> Cells(MdTable table, IReadOnlyList<string> row) => Enumerable.Range(0, Columns(table)).Select(c => c < row.Count ? row[c] : "");

    public static string Markdown(MdTable table)
    {
        static string Line(IEnumerable<string> cells) => "| " + string.Join(" | ", cells) + " |";
        var marks = Enumerable.Range(0, Columns(table)).Select(c => c >= table.Align.Count ? "---" : table.Align[c] switch
        {
            MdAlign.Left => ":---", MdAlign.Center => ":---:", MdAlign.Right => "---:", _ => "---",
        });
        // A bar inside a cell needs its backslash again.
        IEnumerable<string> Row(IReadOnlyList<string> row) => Cells(table, row).Select(c => c.Replace("\\|", "|").Replace("|", "\\|").Replace("\n", "<br>"));
        return string.Join("\n", [Line(Row(table.Rows[0])), Line(marks), .. table.Rows.Skip(1).Select(r => Line(Row(r)))]);
    }

    public static string Csv(MdTable table)
    {
        static string Field(string text) => text.IndexOfAny([',', '"', '\n', '\r']) >= 0 ? "\"" + text.Replace("\"", "\"\"") + "\"" : text;
        return string.Join("\r\n", table.Rows.Select(r => string.Join(",", Cells(table, r).Select(c => Field(Plain(table, c))))));
    }

    public static string Html(MdTable table)
    {
        var html = new StringBuilder("<table>\n");
        for (var r = 0; r < table.Rows.Count; r++)
        {
            var tag = r == 0 ? "th" : "td";
            html.Append("  <tr>");
            foreach (var cell in Cells(table, table.Rows[r])) html.Append($"<{tag}>{WebUtility.HtmlEncode(Plain(table, cell)).Replace("\n", "<br>")}</{tag}>");
            html.Append("</tr>\n");
        }
        return html.Append("</table>").ToString();
    }

    /// <summary>A piece of HTML as Windows' clipboard format "HTML Format" holds it: with the places of its parts, in bytes.</summary>
    public static string ClipboardHtml(string fragment)
    {
        const string start = "<html><body>\r\n<!--StartFragment-->", end = "<!--EndFragment-->\r\n</body></html>";
        static string Head(int from, int fragmentFrom, int fragmentTo, int to) =>
            $"Version:0.9\r\nStartHTML:{from:D10}\r\nEndHTML:{to:D10}\r\nStartFragment:{fragmentFrom:D10}\r\nEndFragment:{fragmentTo:D10}\r\n";
        var head = Head(0, 0, 0, 0).Length;
        var from = head + start.Length;
        var to = from + Encoding.UTF8.GetByteCount(fragment);
        return Head(head, from, to, to + end.Length) + start + fragment + end;
    }
}
