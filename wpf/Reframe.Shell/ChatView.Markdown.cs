using System.Text;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ChatView
{
    static readonly HashSet<string> CodeKeywords = new(StringComparer.Ordinal)
    {
        "if", "else", "for", "foreach", "while", "do", "switch", "case", "match", "return", "break", "continue",
        "fn", "func", "function", "def", "class", "struct", "enum", "interface", "trait", "impl", "record",
        "namespace", "using", "import", "export", "from", "pub", "public", "private", "protected", "internal",
        "static", "readonly", "const", "let", "var", "mut", "async", "await", "try", "catch", "finally", "throw",
        "new", "null", "nil", "None", "true", "false", "True", "False", "void", "bool", "int", "long", "double",
        "string", "self", "this", "super", "in", "is", "as", "where", "select", "yield", "type", "mod", "use",
        "crate", "ref", "out",
    };

    /// <summary>The Markdown the answers use (MarkdownLite): headings, lists, fenced code, bold and inline code. One read-only
    /// document, so a selection can run across paragraphs (and be added to the message box).</summary>
    static UIElement Markdown(string text, string brush = "textBrush") => RenderMarkdown(text, brush, interactiveLinks: true, highlightCode: false);

    /// <summary>Shared Markdown renderer for interview and plan review panes: inert links (including inside tables, never shell or
    /// resource navigation) and optional local syntax emphasis for fenced code blocks.</summary>
    internal static UIElement InterviewMarkdown(string text, bool highlight, bool fixedPitch) =>
        RenderMarkdown(text, "textBrush", interactiveLinks: false, highlightCode: highlight, fixedPitch: fixedPitch);

    static UIElement RenderMarkdown(string text, string brush, bool interactiveLinks, bool highlightCode, bool fixedPitch = false)
    {
        var doc = NewDocument(brush, 14);
        if (fixedPitch) doc.FontFamily = AgentInterviewCommon.MonoFont;
        foreach (var block in MarkdownLite.Parse(text))
        {
            Paragraph paragraph;
            switch (block.Kind)
            {
                case MdBlockKind.Table when block.Cells is { Count: > 0 } cells:
                    doc.Blocks.Add(TableOf(cells, interactiveLinks));
                    continue;
                case MdBlockKind.Code:
                    paragraph = new Paragraph
                    {
                        FontFamily = new FontFamily("Consolas"), FontSize = 12, Background = B("surfaceBrush"), Padding = new Thickness(10, 8, 10, 8), Margin = new Thickness(0, 4, 0, 4),
                    };
                    if (highlightCode) AddHighlightedCode(paragraph, block.Raw);
                    else paragraph.Inlines.Add(new Run(block.Raw));
                    break;
                case MdBlockKind.Bullet:
                    paragraph = new Paragraph { Margin = new Thickness(30, 2, 0, 2), TextIndent = -22 };
                    paragraph.Inlines.Add(new Run(block.Marker + " ") { Foreground = B("mutedBrush") });
                    AddSpans(paragraph, block.Spans, interactiveLinks);
                    break;
                case MdBlockKind.Heading:
                    paragraph = new Paragraph { FontWeight = FontWeights.SemiBold, FontSize = block.Level == 1 ? 17 : block.Level == 2 ? 15 : 14, Margin = new Thickness(0, 8, 0, 4) };
                    AddSpans(paragraph, block.Spans, interactiveLinks);
                    break;
                default:
                    paragraph = new Paragraph { Margin = new Thickness(0, 5, 0, 5) };
                    AddSpans(paragraph, block.Spans, interactiveLinks);
                    break;
            }
            doc.Blocks.Add(paragraph);
        }
        return Selectable(doc, interactiveLinks);
    }

    static void AddSpans(Paragraph paragraph, IReadOnlyList<MdSpan> spans, bool interactiveLinks)
    {
        foreach (var span in spans)
        {
            var run = new Run(span.Text);
            if (span.Bold) run.FontWeight = FontWeights.Bold;
            if (span.Code)
            {
                run.FontFamily = new FontFamily("Consolas");
                run.Background = B("surfaceBrush");
            }
            // A web address opens in the browser when interactive; in interview views or for other targets it stays inert text.
            if (interactiveLinks && span.Link is { } link && Uri.TryCreate(link, UriKind.Absolute, out var uri) && (uri.Scheme == Uri.UriSchemeHttp || uri.Scheme == Uri.UriSchemeHttps))
            {
                var hyperlink = new Hyperlink(run) { NavigateUri = uri, ToolTip = uri.AbsoluteUri, Foreground = B("accentBrush"), Cursor = Cursors.Hand };
                hyperlink.Click += (_, _) =>
                {
                    try { System.Diagnostics.Process.Start(new System.Diagnostics.ProcessStartInfo(uri.AbsoluteUri) { UseShellExecute = true }); }
                    catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException) { }
                };
                paragraph.Inlines.Add(hyperlink);
            }
            else paragraph.Inlines.Add(run);
        }
    }

    static void AddHighlightedCode(Paragraph paragraph, string raw)
    {
        if (raw.Length == 0)
        {
            paragraph.Inlines.Add(new Run(""));
            return;
        }
        var plain = new StringBuilder();
        void FlushPlain()
        {
            if (plain.Length == 0) return;
            paragraph.Inlines.Add(new Run(plain.ToString()));
            plain.Clear();
        }
        for (var i = 0; i < raw.Length;)
        {
            var c = raw[i];
            if (c == '/' && i + 1 < raw.Length && raw[i + 1] == '/')
            {
                FlushPlain();
                var end = raw.IndexOf('\n', i + 2);
                if (end < 0) end = raw.Length;
                paragraph.Inlines.Add(new Run(raw[i..end]) { Foreground = B("mutedBrush"), FontStyle = FontStyles.Italic });
                i = end;
            }
            else if (c == '/' && i + 1 < raw.Length && raw[i + 1] == '*')
            {
                FlushPlain();
                var end = raw.IndexOf("*/", i + 2, StringComparison.Ordinal);
                end = end < 0 ? raw.Length : end + 2;
                paragraph.Inlines.Add(new Run(raw[i..end]) { Foreground = B("mutedBrush"), FontStyle = FontStyles.Italic });
                i = end;
            }
            else if (c == '#' && (i == 0 || raw[i - 1] is '\n' or ' ' or '\t'))
            {
                FlushPlain();
                var end = raw.IndexOf('\n', i + 1);
                if (end < 0) end = raw.Length;
                paragraph.Inlines.Add(new Run(raw[i..end]) { Foreground = B("mutedBrush"), FontStyle = FontStyles.Italic });
                i = end;
            }
            else if (c is '"' or '\'' or '`')
            {
                FlushPlain();
                var j = i + 1;
                while (j < raw.Length)
                {
                    if (raw[j] == '\\' && c != '`' && j + 1 < raw.Length) { j += 2; continue; }
                    if (raw[j] == c) { j++; break; }
                    if (raw[j] == '\n' && c != '`') break;
                    j++;
                }
                paragraph.Inlines.Add(new Run(raw[i..j]) { Foreground = B("okBrush"), Background = B("surface-2Brush") });
                i = j;
            }
            else if (char.IsLetter(c) || c == '_')
            {
                var j = i + 1;
                while (j < raw.Length && (char.IsLetterOrDigit(raw[j]) || raw[j] == '_')) j++;
                var word = raw[i..j];
                if (CodeKeywords.Contains(word))
                {
                    FlushPlain();
                    paragraph.Inlines.Add(new Run(word) { Foreground = B("accentBrush"), FontWeight = FontWeights.Bold });
                }
                else plain.Append(word);
                i = j;
            }
            else if (char.IsDigit(c) && (i == 0 || !(char.IsLetterOrDigit(raw[i - 1]) || raw[i - 1] == '_')))
            {
                FlushPlain();
                var j = i + 1;
                if (c == '0' && j < raw.Length && raw[j] is 'x' or 'X')
                {
                    j++;
                    while (j < raw.Length && (Uri.IsHexDigit(raw[j]) || raw[j] == '_')) j++;
                }
                else
                {
                    while (j < raw.Length && (char.IsDigit(raw[j]) || raw[j] == '_')) j++;
                    if (j + 1 < raw.Length && raw[j] == '.' && char.IsDigit(raw[j + 1]))
                    {
                        j++;
                        while (j < raw.Length && (char.IsDigit(raw[j]) || raw[j] == '_')) j++;
                    }
                }
                paragraph.Inlines.Add(new Run(raw[i..j]) { Foreground = B("warnBrush"), FontWeight = FontWeights.SemiBold });
                i = j;
            }
            else
            {
                plain.Append(c);
                i++;
            }
        }
        FlushPlain();
    }

    /// <summary>A Markdown table: the header row shaded and bold, thin borders, each cell's Markdown.</summary>
    static Table TableOf(IReadOnlyList<IReadOnlyList<string>> cells, bool interactiveLinks)
    {
        var columns = cells.Max(r => r.Count);
        var table = new Table { CellSpacing = 0, Margin = new Thickness(0, 6, 0, 6), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1, 1, 0, 0) };
        for (var c = 0; c < columns; c++) table.Columns.Add(new TableColumn());
        var group = new TableRowGroup();
        for (var r = 0; r < cells.Count; r++)
        {
            var row = new TableRow();
            if (r == 0)
            {
                row.FontWeight = FontWeights.SemiBold;
                row.Background = B("surfaceBrush");
            }
            for (var c = 0; c < columns; c++)
            {
                var paragraph = new Paragraph { Margin = new Thickness(0) };
                if (c < cells[r].Count) AddSpans(paragraph, MarkdownLite.Spans(cells[r][c]), interactiveLinks);
                row.Cells.Add(new TableCell(paragraph) { BorderBrush = B("borderBrush"), BorderThickness = new Thickness(0, 0, 1, 1), Padding = new Thickness(8, 4, 8, 4) });
            }
            group.Rows.Add(row);
        }
        table.RowGroups.Add(group);
        return table;
    }

    static FlowDocument NewDocument(string brush, double size) => new()
    {
        PagePadding = new Thickness(0), Foreground = B(brush), FontSize = size, FontFamily = new TextBlock { Style = S("Text13") }.FontFamily, Background = Brushes.Transparent,
    };

    /// <summary>A read-only box around the document: text can be selected and copied. Its mouse wheel goes to the chat's scroll.</summary>
    static RichTextBox Selectable(FlowDocument doc, bool interactiveLinks = true)
    {
        var box = new RichTextBox
        {
            Document = doc, IsReadOnly = true, IsReadOnlyCaretVisible = false, Background = Brushes.Transparent, BorderThickness = new Thickness(0), Padding = new Thickness(0),
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled, IsInactiveSelectionHighlightEnabled = true,
            FocusVisualStyle = null, Cursor = Cursors.IBeam,
            // Links in the document can be clicked when interactive (the text stays read-only).
            IsDocumentEnabled = interactiveLinks,
        };
        box.PreviewMouseWheel += (_, e) =>
        {
            if (e.Handled || box.Parent is not UIElement parent) return;
            e.Handled = true;
            parent.RaiseEvent(new MouseWheelEventArgs(e.MouseDevice, e.Timestamp, e.Delta) { RoutedEvent = UIElement.MouseWheelEvent, Source = box });
        };
        return box;
    }

    /// <summary>A message of plain text (no Markdown), selectable.</summary>
    static UIElement Plain(string text, string brush)
    {
        var doc = NewDocument(brush, 14);
        doc.Blocks.Add(new Paragraph(new Run(text)) { Margin = new Thickness(0) });
        return Selectable(doc);
    }
}
