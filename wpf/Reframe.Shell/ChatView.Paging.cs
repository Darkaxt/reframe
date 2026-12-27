using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Moving through a long conversation: the window of the transcript that is loaded (earlier, later, back to the
/// end) and the timeline of your messages.</summary>
sealed partial class ChatView
{
    // What a position may be off the end and still be it: layout rounds.
    const double Rounding = 1;
    bool timelineOpen;
    string timelineSignature = "";
    sealed record TimelineRow(string When, string Text, long Offset);
    // Your messages as last known at the end, for the Up key while the view shows an earlier part.
    IReadOnlyList<SentMessage> sentBefore = [];

    /// <summary>The buttons at the loaded part's two ends and "Jump to latest", and the scrolling that loads more.</summary>
    (Button Earlier, Button Later, Button Latest) BuildPaging()
    {
        var earlier = new Button
        {
            Style = S("IconButton"), Width = double.NaN, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 0, 0, 8),
            Visibility = Visibility.Collapsed, ToolTip = "Load the earlier part of this conversation",
            Content = new TextBlock { Text = "Show earlier messages", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(10, 2, 10, 2) },
        };
        earlier.Click += (_, _) => LoadEarlier();
        var later = new Button
        {
            Style = S("IconButton"), Width = double.NaN, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 8, 0, 0),
            Visibility = Visibility.Collapsed, ToolTip = "Load the next part of this conversation",
            Content = new TextBlock { Text = "Show later messages", Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(10, 2, 10, 2) },
        };
        later.Click += (_, _) => LoadLater();
        scroll.ScrollChanged += (_, e) =>
        {
            var atEnd = scroll.VerticalOffset >= scroll.ScrollableHeight - Rounding;
            // Moved by you, not by the content: that decides whether the end is followed.
            if (e.VerticalChange < 0 && e.ViewportHeightChange == 0 && e.ExtentHeightChange >= 0) following = false;
            if (e.ExtentHeightChange != 0 || e.ViewportHeightChange != 0)
            {
                if (following && attached) scroll.ScrollToEnd();
            }
            else following = attached && atEnd;
            ShowLatest();
            if (e.VerticalChange < 0 && scroll.VerticalOffset < 40) LoadEarlier();
            else if (e.VerticalChange > 0 && !attached && scroll.VerticalOffset >= scroll.ScrollableHeight - 40) LoadLater();
        };
        var latest = new Button
        {
            Style = S("IconButton"), Width = double.NaN, Height = 30, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Bottom,
            Margin = new Thickness(0, 0, 0, 10), Visibility = Visibility.Collapsed, ToolTip = "Back to the end of the conversation",
            Content = new Border
            {
                Background = B("surface-2Brush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(15), Padding = new Thickness(12, 4, 12, 4),
                Child = new TextBlock { Text = "Jump to latest  ↓", Style = S("Text12"), Foreground = B("textBrush") },
            },
        };
        latest.Click += (_, _) => JumpToLatest();
        return (earlier, later, latest);
    }

    /// <summary>"Jump to latest" shows whenever the end is not in sight.</summary>
    void ShowLatest() =>
        latest.Visibility = attached && (following || scroll.VerticalOffset >= scroll.ScrollableHeight - Rounding) ? Visibility.Collapsed : Visibility.Visible;

    /// <summary>A row was opened or closed: the view stays at it instead of following the end.</summary>
    void Opened() => following = false;

    /// <summary>The timeline's card, hidden until its button shows it.</summary>
    (Border Card, ListBox List, TextBox Filter, TextBlock Count) BuildTimeline()
    {
        // The timeline: your messages, newest first; a click loads the conversation from there.
        var timelineFilter = new TextBox { Style = S("SearchBox"), Tag = "Filter your messages", Margin = new Thickness(0, 0, 0, 6) };
        System.Windows.Automation.AutomationProperties.SetName(timelineFilter, "Filter your messages");
        timelineFilter.TextChanged += (_, _) => RefreshTimeline();
        var timelineCount = new TextBlock { Style = S("Text12"), Foreground = B("mutedBrush"), Margin = new Thickness(0, 0, 0, 6) };
        var timelineList = TimelineList();
        var timelineHead = new TextBlock { Text = "Your messages", Style = S("Text13"), Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold, Margin = new Thickness(0, 0, 0, 8) };
        var timelinePanel = new DockPanel { Margin = new Thickness(12, 12, 12, 10) };
        foreach (var top in new FrameworkElement[] { timelineHead, timelineFilter, timelineCount })
        {
            DockPanel.SetDock(top, Dock.Top);
            timelinePanel.Children.Add(top);
        }
        timelinePanel.Children.Add(timelineList);
        var timelineCard = new Border
        {
            Width = 330, Visibility = Visibility.Collapsed, BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Margin = new Thickness(0, 6, 18, 14),
            VerticalAlignment = VerticalAlignment.Top, HorizontalAlignment = HorizontalAlignment.Right, BorderBrush = B("borderBrush"), Background = B("surfaceBrush"),
            Effect = new System.Windows.Media.Effects.DropShadowEffect { BlurRadius = 24, ShadowDepth = 4, Opacity = 0.45, Color = Colors.Black },
            Child = timelinePanel,
        };
        return (timelineCard, timelineList, timelineFilter, timelineCount);
    }

    /// <summary>Another conversation, or the transcript written anew: its messages are listed from the start.</summary>
    void NewIndex()
    {
        (index, timelineSignature) = (new TranscriptIndex(), "");
        RefreshTimeline();
    }

    /// <summary>Brings the index up to the file's end (off the UI thread), once the timeline or a load has wanted it.</summary>
    async void UpdateIndex(string file)
    {
        if (!indexWanted || indexing) return;
        indexing = true;
        var building = index;
        try
        {
            var changed = await Task.Run(() => building.Extend(file));
            if (changed && ReferenceEquals(building, index)) RefreshTimeline();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        finally
        {
            indexing = false;
        }
        if (ReferenceEquals(building, index)) timelineCount.Text = TimelineCountText();
    }

    /// <summary>Loads Chunk more before the window (whole turns where the index knows them), letting go of its far end when
    /// it gets over MaxWindow, and keeps the view where it was.</summary>
    void LoadEarlier()
    {
        if (loadingEarlier || start <= 0) return;
        indexWanted = true;
        var from = index.TurnAtOrBefore(start - Chunk) ?? Math.Max(0, start - Chunk);
        var to = attached ? long.MaxValue : offset;
        if (Math.Min(to, offset) - from > MaxWindow && index.TurnAtOrAfter(from + MaxWindow) is { } cut && cut > start && cut < offset) to = cut;
        _ = LoadWindow(from, to, Placement.Keep);
    }

    /// <summary>Loads Chunk more after a window away from the end (up to the end, which attaches it again), letting go of
    /// its start when it gets over MaxWindow, and keeps the view where it was.</summary>
    void LoadLater()
    {
        if (loadingEarlier || attached || path is not { } file) return;
        indexWanted = true;
        var length = LengthOf(file);
        if (length == 0) return;
        // Up to the next turn a chunk on (or a chunk on while the index has not got there yet), or the end.
        var to = index.Scanned < offset + Chunk && offset + Chunk < length ? offset + Chunk
            : index.TurnAtOrAfter(offset + Chunk) is { } next && next < length ? next : long.MaxValue;
        var from = start;
        var end = Math.Min(to, length);
        if (end - from > MaxWindow && index.TurnAtOrAfter(end - MaxWindow) is { } cut && cut > start && cut < offset) from = cut;
        _ = LoadWindow(from, to, Placement.Keep);
    }

    /// <summary>The timeline's jump: the conversation from that message on (about two chunks), that message at the top.</summary>
    void JumpTo(long mark)
    {
        if (loadingEarlier) return;
        var to = index.TurnAtOrAfter(mark + 2L * Chunk) is { } next && path is { } file && next < LengthOf(file) ? next : long.MaxValue;
        _ = LoadWindow(mark, to, Placement.First);
    }

    /// <summary>Back to the end of the conversation, as the view opens.</summary>
    void JumpToLatest()
    {
        if (loadingEarlier) return;
        following = true;
        if (attached)
        {
            scroll.ScrollToEnd();
            ShowLatest();
            return;
        }
        attached = true;
        start = -1;
        Refresh(true);
        ShowNow();
    }

    enum Placement { Keep, First, End, Grow }

    /// <summary>Loads the window [from, to) (to the end of the file for long.MaxValue) off the UI thread and draws it; the
    /// view keeps the turn it showed at the top where it was, or shows the window's first turn at the top, or its end. A window that
    /// grew does the first or the last of these, as the end is followed, and nothing when no line was completed. Both ends are moved
    /// out to whole lines, so a line longer than a chunk is in it too, and an end that holds only results of calls before it starts
    /// earlier.</summary>
    async Task LoadWindow(long from, long to, Placement placement)
    {
        if (loadingEarlier || path is not { } file) return;
        loadingEarlier = true;
        try
        {
            var (fresh, first, end, follow) = await Task.Run(() =>
            {
                using var stream = TranscriptHistory.Open(file);
                var length = stream.Length;
                for (long begin = from, back = Chunk; ; back *= 2)
                {
                    var lines = new List<string>();
                    var firstAt = -1L;
                    var endAt = TranscriptReader.Scan(stream, TranscriptReader.LineStart(stream, begin), to < length ? TranscriptReader.LineEnd(stream, to) : length, (lineAt, line) =>
                    {
                        if (firstAt < 0) firstAt = lineAt;
                        lines.Add(System.Text.Encoding.UTF8.GetString(line));
                    });
                    if (firstAt < 0) firstAt = endAt;
                    var loaded = new TranscriptModel();
                    loaded.Append(lines);
                    if (placement == Placement.End && firstAt > 0 && ChatTurns.Build(loaded.Items).Count == 0)
                    {
                        begin = firstAt - back;
                        continue;
                    }
                    TranscriptTail? atEnd = null;
                    if (endAt >= TranscriptReader.LineStart(stream, length)) (atEnd = new TranscriptTail()).Start(stream, firstAt, endAt);
                    return (loaded, firstAt, endAt, atEnd);
                }
            });
            if (path != file) return; // another conversation meanwhile
            if (placement == Placement.Grow)
            {
                if (end <= offset) return; // its line is not whole yet
                placement = following ? Placement.End : Placement.Keep;
                firstSize = end - first;
            }
            // Where the view is now: you may have scrolled since the load began.
            var anchor = placement == Placement.Keep ? Anchor() : null;
            var fromBottom = scroll.ExtentHeight - scroll.VerticalOffset;
            if (attached) sentBefore = Sent();
            (model, start, offset) = (fresh, first, end);
            attached = follow is not null;
            if (follow is not null) tail = follow;
            following = outdated = false;
            if (placement == Placement.End) firstSize = end - first;
            Render(placement == Placement.End);
            if (attached) Confirm();
            scroll.UpdateLayout();
            if (anchor is { } keep && turns.FindIndex(t => t.Key == keep.Key) is var found and >= 0)
                scroll.ScrollToVerticalOffset(scroll.VerticalOffset + Top(found) - keep.Y);
            else if (placement == Placement.Keep)
                scroll.ScrollToVerticalOffset(Math.Max(0, scroll.ExtentHeight - fromBottom));
            else if (placement == Placement.First && turns.Count > 0)
                scroll.ScrollToVerticalOffset(Math.Max(0, scroll.VerticalOffset + Top(0) - 8));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            loadedAt = 0;
        }
        finally
        {
            loadingEarlier = false;
        }
    }

    /// <summary>Where a turn's top is, from the top of the visible part of the conversation.</summary>
    double Top(int turn) => turnRows.Children[turn].TransformToAncestor(scroll).Transform(new Point(0, 0)).Y;

    /// <summary>The first turn on screen and where its top is (to keep it there when the window changes). The window's first
    /// turn may be cut (it may start inside a turn), and is drawn again whole, so the next one is taken when it is on screen too.</summary>
    (string Key, double Y)? Anchor()
    {
        if (!IsVisible) return null;
        for (var n = 0; n < turns.Count; n++)
        {
            if (Top(n) + turnRows.Children[n].RenderSize.Height <= 0) continue;
            if (n == 0 && turns.Count > 1 && Top(1) < scroll.ViewportHeight) n = 1;
            return (turns[n].Key, Top(n));
        }
        return null;
    }

    // ---------- the timeline ----------

    void ShowTimeline(bool show)
    {
        timelineOpen = show;
        timelineCard.Visibility = show ? Visibility.Visible : Visibility.Collapsed;
        side.Visibility = sideOpen && !show ? Visibility.Visible : Visibility.Collapsed;
        if (!show) return;
        indexWanted = true;
        timelineSignature = "";
        RefreshTimeline();
        if (path is { } file) UpdateIndex(file);
        timelineFilter.Focus();
    }

    /// <summary>How long the transcript is now; 0 when it is gone (a thread can be deleted at any moment).</summary>
    static long LengthOf(string file)
    {
        try { return TranscriptHistory.Length(file); }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return 0; }
    }

    string TimelineCountText()
    {
        var mine = index.Marks.Count(m => m.Mine);
        var reading = indexing || path is { } file && index.Scanned < LengthOf(file) - 1;
        return (mine == 1 ? "1 message" : $"{mine} messages") + (reading ? " so far, reading the conversation…" : "");
    }

    /// <summary>The timeline's rows (your messages that match the filter, newest first), rebuilt when they changed.</summary>
    void RefreshTimeline()
    {
        if (!timelineOpen) return;
        var marks = index.Marks;
        var filter = timelineFilter.Text.Trim();
        var signature = $"{marks.Count}|{(marks.Count > 0 ? marks[^1].Offset : 0)}|{filter}";
        if (signature == timelineSignature) return;
        timelineSignature = signature;
        var culture = CultureInfo.CurrentCulture;
        var today = DateTime.Today;
        List<TimelineRow> list = [.. marks.Where(m => m.Mine && (filter.Length == 0 || m.Text.Contains(filter, StringComparison.CurrentCultureIgnoreCase)))
            .Reverse()
            .Select(m => new TimelineRow(m.At is { } at ? (at.LocalDateTime.Date == today ? "Today " : at.LocalDateTime.Date == today.AddDays(-1) ? "Yesterday " : at.LocalDateTime.ToString("ddd d MMM ", culture)) + at.LocalDateTime.ToString("HH:mm", culture) : "", m.Text, m.Offset))];
        timelineList.ItemsSource = list;
        timelineCount.Text = TimelineCountText();
    }

    /// <summary>The timeline's list: only the rows on screen exist (a virtualizing list), a click or Enter jumps there.</summary>
    ListBox TimelineList()
    {
        var when = new FrameworkElementFactory(typeof(TextBlock));
        when.SetBinding(TextBlock.TextProperty, new System.Windows.Data.Binding(nameof(TimelineRow.When)));
        when.SetValue(StyleProperty, S("Text12"));
        when.SetValue(TextBlock.ForegroundProperty, B("mutedBrush"));
        var text = new FrameworkElementFactory(typeof(TextBlock));
        text.SetBinding(TextBlock.TextProperty, new System.Windows.Data.Binding(nameof(TimelineRow.Text)));
        text.SetValue(StyleProperty, S("Text13"));
        text.SetValue(TextBlock.ForegroundProperty, B("textBrush"));
        text.SetValue(TextBlock.TextWrappingProperty, TextWrapping.Wrap);
        text.SetValue(TextBlock.TextTrimmingProperty, TextTrimming.CharacterEllipsis);
        text.SetValue(MaxHeightProperty, 38.0);
        var row = new FrameworkElementFactory(typeof(StackPanel));
        row.SetValue(MarginProperty, new Thickness(8, 6, 8, 6));
        row.AppendChild(when);
        row.AppendChild(text);

        var frame = new FrameworkElementFactory(typeof(Border), "Frame");
        frame.SetValue(Border.CornerRadiusProperty, new CornerRadius(8));
        frame.SetValue(Border.BackgroundProperty, Brushes.Transparent);
        frame.AppendChild(new FrameworkElementFactory(typeof(ContentPresenter)));
        var template = new ControlTemplate(typeof(ListBoxItem)) { VisualTree = frame };
        foreach (var property in new[] { IsMouseOverProperty, ListBoxItem.IsSelectedProperty })
        {
            var highlight = new Trigger { Property = property, Value = true };
            highlight.Setters.Add(new Setter(Border.BackgroundProperty, B("surface-2Brush"), "Frame"));
            template.Triggers.Add(highlight);
        }
        var container = new Style(typeof(ListBoxItem));
        container.Setters.Add(new Setter(Control.TemplateProperty, template));
        container.Setters.Add(new Setter(CursorProperty, Cursors.Hand));
        container.Setters.Add(new EventSetter(MouseLeftButtonUpEvent, new MouseButtonEventHandler((sender, _) =>
        {
            if (sender is ListBoxItem { DataContext: TimelineRow picked }) JumpTo(picked.Offset);
        })));
        container.Setters.Add(new EventSetter(KeyDownEvent, new KeyEventHandler((sender, e) =>
        {
            if (e.Key == Key.Enter && sender is ListBoxItem { DataContext: TimelineRow picked })
            {
                e.Handled = true;
                JumpTo(picked.Offset);
            }
        })));
        var list = new ListBox
        {
            Background = Brushes.Transparent, BorderThickness = new Thickness(0), Foreground = B("textBrush"),
            ItemTemplate = new DataTemplate { VisualTree = row }, ItemContainerStyle = container,
        };
        ScrollViewer.SetHorizontalScrollBarVisibility(list, ScrollBarVisibility.Disabled);
        VirtualizingPanel.SetIsVirtualizing(list, true);
        VirtualizingPanel.SetVirtualizationMode(list, VirtualizationMode.Recycling);
        System.Windows.Automation.AutomationProperties.SetName(list, "Your messages");
        return list;
    }
}
