using System.Net;
using System.Text;

namespace Reframe.Shell.Core;

/// <summary>A table of an answer as text for the clipboard.</summary>
public static class MarkdownTable
{
    /// <summary>A cell as it reads, without its marks.</summary>
    public static string Plain(string cell) => string.Concat(MarkdownLite.Spans(cell).Select(s => s.Text));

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
        return string.Join("\r\n", table.Rows.Select(r => string.Join(",", Cells(table, r).Select(c => Field(Plain(c))))));
    }

    public static string Html(MdTable table)
    {
        var html = new StringBuilder("<table>\n");
        for (var r = 0; r < table.Rows.Count; r++)
        {
            var tag = r == 0 ? "th" : "td";
            html.Append("  <tr>");
            foreach (var cell in Cells(table, table.Rows[r])) html.Append($"<{tag}>{WebUtility.HtmlEncode(Plain(cell)).Replace("\n", "<br>")}</{tag}>");
            html.Append("</tr>\n");
        }
        return html.Append("</table>").ToString();
    }
}
