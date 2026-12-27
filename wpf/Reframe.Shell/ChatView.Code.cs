using System.Globalization;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Data;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Code blocks and tables: elements in an answer's document, each with its buttons.</summary>
sealed partial class ChatView
{
    /// <summary>Whether the turn this is in has ended (set on the turn, known to everything in it).</summary>
    static readonly DependencyProperty EndedProperty = DependencyProperty.RegisterAttached("Ended", typeof(bool), typeof(ChatView),
        new FrameworkPropertyMetadata(false, FrameworkPropertyMetadataOptions.Inherits));

    static readonly Dictionary<string, Brush> codeBrushes = [];

    FrameworkElement CodeBlock(MdCode code)
    {
        var fence = CodeFence.Of(code.Info);
        var paragraph = new Paragraph(new Run(code.Text)) { Margin = new Thickness(0) };
        var doc = new FlowDocument(paragraph) { PagePadding = new Thickness(0), FontFamily = Mono, FontSize = 12.5, Foreground = B("textBrush") };
        var box = Selectable(doc);
        AutomationProperties.SetName(box, "Code: " + fence.Title);
        var wide = WidthOf(code.Text);
        var wrap = thread.WrapCode();
        void Wrap()
        {
            // A page as wide as its longest line does not wrap; without a width it is as wide as the block.
            doc.PageWidth = wrap ? double.NaN : wide;
            box.HorizontalScrollBarVisibility = wrap ? ScrollBarVisibility.Disabled : ScrollBarVisibility.Auto;
        }
        Wrap();
        var name = Text(fence.File is { } file ? System.IO.Path.GetFileName(file.Replace('/', '\\')) : fence.Title);
        name.ToolTip = fence.File;
        var buttons = new StackPanel { Orientation = Orientation.Horizontal };
        if (fence.ToRun(code.Text, code.Closed, !thread.Gemini) is { } ask)
        {
            // Nothing runs from here: it goes in the box, and you send it. Once the turn has ended, so its blocks are the last word.
            var put = Word("Put in message box", () => PutInBox(ask), "Put this command in the message box; you send it");
            put.SetBinding(VisibilityProperty, new Binding { Path = new PropertyPath(EndedProperty), RelativeSource = RelativeSource.Self, Converter = new BooleanToVisibilityConverter() });
            buttons.Children.Add(put);
        }
        Button wrapper = null!;
        wrapper = Word(wrap ? "Unwrap" : "Wrap", () =>
        {
            wrap = !wrap;
            Wrap();
            ((TextBlock)wrapper.Content).Text = wrap ? "Unwrap" : "Wrap";
        }, "Wrap long lines, or scroll them sideways");
        buttons.Children.Add(wrapper);
        buttons.Children.Add(CopyButton(() => code.Text, "Copy the code"));
        _ = ColorAsync(paragraph, box, code.Text, fence.Colors);
        return BlockFrame(name, buttons, box);
    }

    /// <summary>The frame of a code block or a table: its name and buttons over it.</summary>
    static Border BlockFrame(TextBlock name, StackPanel buttons, FrameworkElement body)
    {
        var head = new DockPanel { Margin = new Thickness(12, 3, 4, 0) };
        DockPanel.SetDock(buttons, Dock.Right);
        head.Children.Add(buttons);
        head.Children.Add(name);
        body.Margin = new Thickness(12 - Inset, 2, 12 - Inset, 10);
        // The document around it has the text cursor.
        return new Border
        {
            Background = B("codeBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Cursor = Cursors.Arrow,
            Child = new StackPanel { Children = { head, body } },
        };
    }

    static double WidthOf(string text)
    {
        var longest = "";
        foreach (var line in text.Split('\n'))
            if (line.Length > longest.Length) longest = line;
        // Text the font has no glyphs for is wider: measured, up to a length that says enough.
        var measured = longest.Length > 2000 ? longest[..2000] : longest;
        var width = new FormattedText(measured.Replace("\t", "        "), CultureInfo.InvariantCulture, FlowDirection.LeftToRight, new Typeface("Consolas"), 12.5, Brushes.White, 1).WidthIncludingTrailingWhitespace;
        return Math.Min(100_000, width * Math.Max(1, longest.Length / (double)Math.Max(1, measured.Length)) + 24);
    }

    /// <summary>Colours the block once they are known; the plain code is there meanwhile, and stays when there are none.</summary>
    static async Task ColorAsync(Paragraph paragraph, RichTextBox box, string code, string language)
    {
        if (language.Length == 0 || code.Length == 0) return;
        var runs = CodeColors.Known(code, language);
        if (runs is null)
        {
            try
            {
                runs = await CodeColors.Of(code, language);
            }
            catch (Exception e)
            {
                System.Diagnostics.Trace.WriteLine($"chat: {language} code of {code.Length} characters was not coloured: {e.Message}");
                return;
            }
        }
        // What you are selecting is left alone.
        if (runs.Count == 0 || !box.Selection.IsEmpty) return;
        paragraph.Inlines.Clear();
        var at = 0;
        foreach (var run in runs)
        {
            if (run.Start > at) paragraph.Inlines.Add(new Run(code[at..run.Start]));
            paragraph.Inlines.Add(new Run(code.Substring(run.Start, run.Length)) { Foreground = CodeBrush(run.Color) });
            at = run.Start + run.Length;
        }
        if (at < code.Length) paragraph.Inlines.Add(new Run(code[at..]));
    }

    static Brush CodeBrush(string color)
    {
        if (codeBrushes.TryGetValue(color, out var known)) return known;
        var brush = new SolidColorBrush((Color)ColorConverter.ConvertFromString(color));
        brush.Freeze();
        return codeBrushes[color] = brush;
    }

    // ---------- tables ----------

    /// <summary>The table for a program that takes formatted text, and its markup for one that does not.</summary>
    static DataObject HtmlOf(MdTable table)
    {
        var html = MarkdownTable.Html(table);
        var data = new DataObject();
        data.SetData(DataFormats.Html, MarkdownTable.ClipboardHtml(html));
        data.SetData(DataFormats.UnicodeText, html);
        return data;
    }

    FrameworkElement TableBlock(MdTable table, bool mine)
    {
        var columns = table.Rows.Max(r => r.Count);
        var paths = new List<(Span, string)>();
        var made = new Table { CellSpacing = 0, Margin = new Thickness(0), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(0, 0, 0, 0) };
        var width = 0.0;
        for (var c = 0; c < columns; c++)
        {
            // As wide as its longest cell, up to where its text wraps.
            var longest = table.Rows.Max(r => c < r.Count ? MarkdownTable.Plain(table, r[c]).Split('\n').Max(l => l.Length) : 0);
            var column = Math.Clamp(longest * 7.6 + 22, 48, 360);
            made.Columns.Add(new TableColumn { Width = new GridLength(column) });
            width += column;
        }
        var group = new TableRowGroup();
        for (var r = 0; r < table.Rows.Count; r++)
        {
            var row = new TableRow();
            if (r == 0) row.FontWeight = FontWeights.SemiBold;
            for (var c = 0; c < columns; c++)
            {
                var cell = Paragraph(c < table.Rows[r].Count ? MarkdownLite.Spans(table.Rows[r][c], table.Html) : [], new Thickness(0), mine, paths);
                cell.TextAlignment = c >= table.Align.Count ? TextAlignment.Left : table.Align[c] switch { MdAlign.Center => TextAlignment.Center, MdAlign.Right => TextAlignment.Right, _ => TextAlignment.Left };
                row.Cells.Add(new TableCell(cell) { BorderBrush = B(r == 0 ? "border-strongBrush" : "borderBrush"), BorderThickness = new Thickness(0, 0, 0, r == table.Rows.Count - 1 ? 0 : 1), Padding = new Thickness(8, 5, 8, 5) });
            }
            group.Rows.Add(row);
        }
        made.RowGroups.Add(group);
        if (paths.Count > 0) _ = LinkWhatExists(paths);
        var doc = new FlowDocument(made) { PagePadding = new Thickness(0), FontFamily = prose!, FontSize = 13, Foreground = B("textBrush"), PageWidth = width + 4, TextAlignment = TextAlignment.Left };
        var box = Selectable(doc);
        box.HorizontalScrollBarVisibility = ScrollBarVisibility.Auto;
        AutomationProperties.SetName(box, $"Table, {table.Rows.Count - 1} rows");
        Button copy = null!;
        copy = Word("Copy", () =>
        {
            var menu = ShellMenus.Build([new MenuSpec("normal", "Copy as Markdown", Action: "md"), new MenuSpec("normal", "Copy as CSV", Action: "csv"), new MenuSpec("normal", "Copy as HTML", Action: "html")], _ => true,
                action => Say(copy, ToClipboard(action switch { "csv" => MarkdownTable.Csv(table), "html" => HtmlOf(table), _ => MarkdownTable.Markdown(table) }) ? "Copied" : "Not copied"));
            menu.PlacementTarget = copy;
            menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Bottom;
            menu.IsOpen = true;
        }, "Copy the table");
        return BlockFrame(Text("table"), new StackPanel { Children = { copy } }, box);
    }
}
