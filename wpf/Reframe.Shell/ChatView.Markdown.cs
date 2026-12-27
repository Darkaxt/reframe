using System.Text;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;
using ListItem = System.Windows.Documents.ListItem;

namespace Reframe.Shell;

/// <summary>Markdown as one read-only document, so a selection can run across paragraphs, lists and code. Code blocks and
/// tables are elements in it that scroll sideways and have buttons; what they hold is copied with the text around them.</summary>
sealed partial class ChatView
{
    static FontFamily? prose;

    /// <summary>The text as it is shown. Yours keeps its HTML tags as text and links the paths written in it.</summary>
    FrameworkElement Markdown(string text, string brush = "textBrush", bool mine = false)
    {
        var doc = new FlowDocument { PagePadding = new Thickness(0), Foreground = B(brush), FontSize = 14, FontFamily = prose ??= new TextBlock { Style = S("Text13") }.FontFamily, Background = Brushes.Transparent };
        var paths = new List<(Span Place, string Path)>();
        AddBlocks(doc.Blocks, MarkdownLite.Parse(text, html: !mine), mine, paths);
        Trim(doc.Blocks);
        if (paths.Count > 0) _ = LinkWhatExists(paths);
        return Selectable(doc);
    }

    /// <summary>Your message, no wider than its longest line when it is plain text.</summary>
    FrameworkElement Hugging(string text)
    {
        var body = Markdown(text, mine: true);
        var longest = 0.0;
        foreach (var block in MarkdownLite.Parse(text, html: false))
        {
            if (block is not MdParagraph paragraph) return body;
            var line = 0.0;
            foreach (var span in paragraph.Spans)
            {
                if (span.Image is not null) return body;
                var face = new Typeface(span.Code ? Mono : prose!, FontStyles.Normal, span.Bold ? FontWeights.Bold : FontWeights.Normal, FontStretches.Normal);
                var parts = span.Text.Split('\n');
                for (var n = 0; n < parts.Length; n++)
                {
                    if (n > 0) line = 0;
                    if (parts[n].Length > 0) line += new FormattedText(parts[n], System.Globalization.CultureInfo.InvariantCulture, FlowDirection.LeftToRight, face, 14, Brushes.White, 1).WidthIncludingTrailingWhitespace;
                    longest = Math.Max(longest, line);
                    if (longest > 1200) return body;
                }
            }
        }
        body.MaxWidth = Math.Ceiling(longest) + 2 * Inset + 4;
        body.HorizontalAlignment = HorizontalAlignment.Left;
        return body;
    }

    /// <summary>No space above the first block nor below the last: the rows around it have theirs.</summary>
    static void Trim(BlockCollection blocks)
    {
        if (blocks.FirstBlock is { } first) first.Margin = first.Margin with { Top = 0 };
        if (blocks.LastBlock is { } last) last.Margin = last.Margin with { Bottom = 0 };
    }

    void AddBlocks(BlockCollection to, IEnumerable<MdBlock> blocks, bool mine, List<(Span, string)> paths)
    {
        foreach (var block in blocks)
            to.Add(block switch
            {
                MdParagraph p => Paragraph(p.Spans, new Thickness(0, 5, 0, 5), mine, paths),
                MdHeading h => HeadingOf(h, mine, paths),
                MdCode c => Embedded(CodeBlock(c), c.Text),
                MdTable t => Embedded(TableBlock(t, mine), MarkdownTable.Markdown(t)),
                MdList l => ListOf(l, mine, paths),
                MdQuote q => QuoteOf(q, mine, paths),
                MdDetails d => DetailsOf(d),
                _ => new Paragraph { BorderBrush = B("border-strongBrush"), BorderThickness = new Thickness(0, 1, 0, 0), FontSize = 1, Margin = new Thickness(0, 12, 0, 12), Tag = "---" },
            });
    }

    Paragraph Paragraph(IReadOnlyList<MdSpan> spans, Thickness margin, bool mine, List<(Span, string)> paths)
    {
        var paragraph = new Paragraph { Margin = margin };
        AddSpans(paragraph.Inlines, spans, mine, paths);
        return paragraph;
    }

    Paragraph HeadingOf(MdHeading heading, bool mine, List<(Span, string)> paths)
    {
        var paragraph = Paragraph(heading.Spans, new Thickness(0, heading.Level < 3 ? 14 : 10, 0, 4), mine, paths);
        paragraph.FontWeight = FontWeights.SemiBold;
        paragraph.FontSize = heading.Level switch { 1 => 20, 2 => 17, 3 => 15.5, _ => 14 };
        if (heading.Level > 4) paragraph.Foreground = B("mutedBrush");
        return paragraph;
    }

    static BlockUIContainer Embedded(FrameworkElement element, string text) => new(element) { Tag = text, Margin = new Thickness(0, 6, 0, 6) };

    List ListOf(MdList list, bool mine, List<(Span, string)> paths)
    {
        var tasks = list.Items.All(i => i.Done is not null);
        // WPF counts from 1: a list from 0 has its numbers written.
        var zero = !tasks && list.Start == 0;
        var made = new List
        {
            MarkerStyle = tasks || zero ? TextMarkerStyle.None : list.Start is null ? TextMarkerStyle.Disc : TextMarkerStyle.Decimal, StartIndex = Math.Max(1, list.Start ?? 1),
            Margin = new Thickness(0, 4, 0, 4), Padding = new Thickness(tasks || zero ? 4 : 26, 0, 0, 0),
        };
        foreach (var item in list.Items)
        {
            var row = new ListItem { Margin = new Thickness(0, 2, 0, 2) };
            AddBlocks(row.Blocks, item.Blocks, mine, paths);
            if (row.Blocks.Count == 0) row.Blocks.Add(new Paragraph());
            Trim(row.Blocks);
            if (zero) Mark(new Run($"{made.ListItems.Count}. "));
            else if (item.Done is { } done) Mark(new Run(done ? "☑ " : "☐ ") { FontFamily = new FontFamily("Segoe UI Symbol"), Foreground = B(done ? "textBrush" : "mutedBrush") });
            void Mark(Run mark)
            {
                if (row.Blocks.FirstBlock is not Paragraph first) row.Blocks.InsertBefore(row.Blocks.FirstBlock, first = new Paragraph { Margin = new Thickness(0) });
                if (first.Inlines.FirstInline is { } words) first.Inlines.InsertBefore(words, mark);
                else first.Inlines.Add(mark);
            }
            made.ListItems.Add(row);
        }
        return made;
    }

    Section QuoteOf(MdQuote quote, bool mine, List<(Span, string)> paths)
    {
        var (glyph, brush) = quote.Alert switch
        {
            "Note" => ("\uE946", "providerGeminiBrush"), "Tip" => ("\uE82F", "okBrush"), "Important" => ("\uE8BD", "textBrush"),
            "Warning" => ("\uE7BA", "warnBrush"), "Caution" => ("\uEA39", "dangerBrush"), _ => ("", "border-strongBrush"),
        };
        var section = new Section
        {
            BorderBrush = B(brush), BorderThickness = new Thickness(3, 0, 0, 0), Padding = new Thickness(12, 2, 0, 2), Margin = new Thickness(0, 6, 0, 6),
        };
        if (quote.Alert is null) section.Foreground = B("mutedBrush");
        AddBlocks(section.Blocks, quote.Blocks, mine, paths);
        Trim(section.Blocks);
        if (quote.Alert is { } alert)
        {
            var label = new Paragraph { Margin = new Thickness(0, 0, 0, 4), Foreground = B(brush), FontWeight = FontWeights.SemiBold };
            label.Inlines.Add(new Run(glyph + " ") { FontFamily = Icons, FontWeight = FontWeights.Normal, Tag = "" });
            label.Inlines.Add(new Run(alert));
            if (section.Blocks.FirstBlock is { } first) section.Blocks.InsertBefore(first, label);
            else section.Blocks.Add(label);
        }
        return section;
    }

    BlockUIContainer DetailsOf(MdDetails details)
    {
        var summary = string.Concat(details.Summary.Select(s => s.Text));
        var shut = true;
        var holder = new StackPanel();
        // Not remembered by a key: the answer's element lives as long as the answer does not change.
        Button head = null!;
        void Draw()
        {
            head.Content = Text((shut ? "▸ " : "▾ ") + (summary.Length > 0 ? summary : "Details"), "textBrush", "Text13");
            while (holder.Children.Count > 1) holder.Children.RemoveAt(1);
            if (!shut) holder.Children.Add(new Border { Margin = new Thickness(14, 2, 0, 4), Child = Boxed(details.Blocks) });
        }
        head = Bare(null, summary.Length > 0 ? summary : "Details", () =>
        {
            shut = !shut;
            Opened();
            Draw();
        });
        head.Padding = new Thickness(0, 4, 0, 4);
        holder.Children.Add(head);
        Draw();
        var text = new StringBuilder(summary);
        return Embedded(holder, text.Append('\n').Append(TextOf(DocumentOf(details.Blocks))).ToString());
    }

    FlowDocument DocumentOf(IReadOnlyList<MdBlock> blocks)
    {
        var doc = new FlowDocument { PagePadding = new Thickness(0), Foreground = B("textBrush"), FontSize = 14, FontFamily = prose!, Background = Brushes.Transparent };
        var paths = new List<(Span, string)>();
        AddBlocks(doc.Blocks, blocks, false, paths);
        Trim(doc.Blocks);
        if (paths.Count > 0) _ = LinkWhatExists(paths);
        return doc;
    }

    RichTextBox Boxed(IReadOnlyList<MdBlock> blocks) => Selectable(DocumentOf(blocks));

    // ---------- the text in a line ----------

    void AddSpans(InlineCollection to, IReadOnlyList<MdSpan> spans, bool mine, List<(Span, string)> paths)
    {
        foreach (var span in spans)
        {
            if (span.Image is { } image)
            {
                to.Add(PictureIn(span, image));
                continue;
            }
            if (mine && !span.Code && span.Link is null)
            {
                var from = 0;
                foreach (var (start, length, path) in LocalFile.In(span.Text))
                {
                    if (start > from) to.Add(Styled(span with { Text = span.Text[from..start] }));
                    var place = new Span(Styled(span with { Text = span.Text.Substring(start, length) }));
                    paths.Add((place, path));
                    to.Add(place);
                    from = start + length;
                }
                if (from < span.Text.Length) to.Add(Styled(span with { Text = span.Text[from..] }));
                continue;
            }
            var run = Styled(span);
            if (span.Link is { } link) to.Add(Linked(run, link));
            else if (span.Code && LocalFile.LooksLikePath(span.Text))
            {
                var place = new Span(run);
                paths.Add((place, span.Text));
                to.Add(place);
            }
            else to.Add(run);
        }
    }

    static Run Styled(MdSpan span)
    {
        var run = new Run(span.Text);
        if (span.Bold) run.FontWeight = FontWeights.Bold;
        if (span.Italic) run.FontStyle = FontStyles.Italic;
        if (span.Strike) run.TextDecorations = TextDecorations.Strikethrough;
        if (span.Code)
        {
            run.FontFamily = Mono;
            run.FontSize = 13;
            run.Background = B("surface-2Brush");
        }
        return run;
    }

    // ---------- the document's box ----------

    // What a RichTextBox keeps free left and right of its document, whatever the document says.
    const double Inset = 5;

    /// <summary>A read-only box around the document: its text can be selected, copied and added to the message box.</summary>
    RichTextBox Selectable(FlowDocument doc)
    {
        var box = new RichTextBox
        {
            Document = doc, IsReadOnly = true, IsReadOnlyCaretVisible = false, Background = Brushes.Transparent, BorderThickness = new Thickness(0), Padding = new Thickness(0), Margin = new Thickness(-Inset, 0, -Inset, 0),
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled, IsInactiveSelectionHighlightEnabled = true,
            FocusVisualStyle = S("FocusRing"), Cursor = Cursors.IBeam, ContextMenu = SelectionMenu,
            // Links, code and tables in the document can be used (the text stays read-only).
            IsDocumentEnabled = true,
        };
        PassWheel(box);
        CommandManager.AddPreviewExecutedHandler(box, (_, e) =>
        {
            // The box a copy is asked of: one inside another has its own.
            if (e.Command != ApplicationCommands.Copy || box.Selection.IsEmpty) return;
            e.Handled = true;
            ToClipboard(TextOf(box.Selection.Start, box.Selection.End));
        });
        return box;
    }

    static string TextOf(FlowDocument doc) => TextOf(doc.ContentStart, doc.ContentEnd);

    /// <summary>The text between two places, as Copy and "Add to chat" give it: what an element stands for (code, a table) is in
    /// it whole, and list items keep their marks.</summary>
    internal static string TextOf(TextPointer from, TextPointer to)
    {
        if (from.CompareTo(to) > 0) (from, to) = (to, from);
        var text = new StringBuilder();
        void Line()
        {
            if (text.Length > 0 && text[^1] != '\n') text.Append('\n');
        }
        var marked = false; // the line holds only a list item's mark so far
        for (var at = from; at is not null && at.CompareTo(to) < 0; at = at.GetNextContextPosition(LogicalDirection.Forward))
            switch (at.GetPointerContext(LogicalDirection.Forward))
            {
                case TextPointerContext.Text:
                    var run = at.GetTextInRun(LogicalDirection.Forward);
                    var left = at.GetOffsetToPosition(to);
                    if (at.Parent is Run { Tag: "" }) break; // an icon
                    text.Append(left < run.Length ? run[..left] : run);
                    marked = false;
                    break;
                case TextPointerContext.EmbeddedElement:
                    if (at.Parent is not BlockUIContainer { Tag: string held }) break;
                    if (!marked) Line();
                    text.Append(held).Append('\n');
                    marked = false;
                    break;
                case TextPointerContext.ElementStart:
                    switch (at.GetAdjacentElement(LogicalDirection.Forward))
                    {
                        case LineBreak:
                            text.Append('\n');
                            break;
                        case ListItem { Parent: List { MarkerStyle: not TextMarkerStyle.None } list } item:
                            Line();
                            text.Append(' ', 2 * Depth(list)).Append(list.MarkerStyle == TextMarkerStyle.Decimal ? $"{list.StartIndex + list.ListItems.TakeWhile(i => i != item).Count()}. " : "- ");
                            marked = true;
                            break;
                        case Paragraph { Tag: string rule }:
                            Line();
                            text.Append(rule);
                            break;
                        case Block when !marked:
                            Line();
                            break;
                    }
                    break;
            }
        return text.ToString().TrimEnd('\n');
    }

    static int Depth(List list)
    {
        var depth = 0;
        for (DependencyObject? at = list.Parent; at is not null; at = (at as FrameworkContentElement)?.Parent)
            if (at is List) depth++;
        return depth;
    }

    ContextMenu? selectionMenu;

    /// <summary>Copy and "Add to chat" for what is selected: one menu for every message.</summary>
    ContextMenu SelectionMenu
    {
        get
        {
            if (selectionMenu is not null) return selectionMenu;
            var copy = new MenuItem { Header = "Copy", InputGestureText = "Ctrl+C", Style = S("ShellMenuItem") };
            var add = new MenuItem { Header = "Add to chat", Style = S("ShellMenuItem") };
            var menu = selectionMenu = new ContextMenu { Style = S("ShellContextMenu"), Items = { copy, add } };
            RichTextBox? Box() => menu.PlacementTarget as RichTextBox;
            string Picked() => Box() is { } box ? TextOf(box.Selection.Start, box.Selection.End) : "";
            menu.Opened += (_, _) => copy.IsEnabled = add.IsEnabled = Box()?.Selection.IsEmpty == false;
            copy.Click += (_, _) => ToClipboard(Picked());
            add.Click += (_, _) => Quote(Picked());
            return menu;
        }
    }
}
