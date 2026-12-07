using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// The Disk pane, beside the Overview: what each thread takes on disk (<see cref="ThreadDisk"/>), not only its
/// transcript, largest first, and the Temp folders that look forgotten. Measured off the UI thread when shown (again
/// when older than <see cref="Stale"/>, or on Refresh); nothing is deleted from here. A thread's card opens its
/// places; an open thread can be shown from there.
/// </summary>
public sealed class DiskPane : Border
{
    static Brush B(string key) => (Brush)Application.Current.FindResource(key);
    static Style S(string key) => (Style)Application.Current.FindResource(key);

    static readonly TimeSpan Stale = TimeSpan.FromMinutes(10);
    /// <summary>Cards drawn before "Show all": hundreds of ended threads would make the pane heavy for nothing.</summary>
    const int FirstCards = 30;

    readonly StackPanel body = new() { MaxWidth = 980, Margin = new Thickness(24, 20, 24, 24) };
    DiskReport? report;
    string? error;
    bool measuring, showAll;
    readonly HashSet<string> expanded = [];

    /// <summary>Where to measure and which threads (called on the UI thread, the measuring runs off it).</summary>
    public Func<(DiskPlaces Places, IReadOnlyCollection<DiskThreadInfo> Threads)>? Inputs { get; set; }
    /// <summary>Whether a thread is open in this shell (its card offers to show it).</summary>
    public Func<string, bool> CanShow { get; set; } = _ => false;
    public event Action<string>? ThreadShown;
    /// <summary>Starts the weekly cleanup round now (<see cref="TempCleanup"/>), and whether one runs.</summary>
    public Func<Task>? TidyUp { get; set; }
    public Func<bool> Tidying { get; set; } = () => false;
    /// <summary>Moves a Claude Code thread's images out of its transcript (<see cref="TranscriptImages"/>) and says what
    /// it did; whether it can now (the thread does not run).</summary>
    public Func<DiskThreadInfo, Task<string>>? MoveImages { get; set; }
    public Func<DiskThreadInfo, bool> CanMoveImages { get; set; } = _ => false;
    readonly HashSet<string> moving = [];
    readonly Dictionary<string, string> moveNotes = [];

    public FrameworkElement Page => body;

    public DiskPane()
    {
        Background = B("bgBrush");
        Child = new ScrollViewer { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = body, Focusable = false };
        AutomationProperties.SetName(this, "Disk");
        IsVisibleChanged += async (_, _) =>
        {
            if (IsVisible && (report is null || DateTimeOffset.Now - report.MeasuredAt > Stale)) await RefreshAsync();
        };
        Render();
    }

    public async Task RefreshAsync()
    {
        if (measuring || Inputs is null) return;
        measuring = true;
        Render();
        try
        {
            var (places, threads) = Inputs();
            report = await Task.Run(() => ThreadDisk.Measure(places, threads, DateTimeOffset.Now));
            error = null;
        }
        catch (Exception e)
        {
            // Any failure: the pane says so (an event handler awaits this; nothing may escape into the dispatcher).
            error = "Measuring failed: " + e.Message;
        }
        finally
        {
            measuring = false;
            Render();
        }
    }

    void Render()
    {
        body.Children.Clear();
        var head = new DockPanel { Margin = new Thickness(0, 0, 0, 16), LastChildFill = true };
        var title = new TextBlock { Text = "Disk", FontSize = 18, FontWeight = FontWeights.Bold, Margin = new Thickness(0, 0, 16, 0) };
        DockPanel.SetDock(title, Dock.Left);
        head.Children.Add(title);
        var refresh = new Button { Style = S("ToolbarButton"), Content = new TextBlock { Text = "Refresh", Style = S("Text12") }, Padding = new Thickness(10, 3, 10, 3), IsEnabled = !measuring };
        refresh.Click += async (_, _) => await RefreshAsync();
        DockPanel.SetDock(refresh, Dock.Right);
        head.Children.Add(refresh);
        if (TidyUp is { } tidyUp)
        {
            var tidying = Tidying();
            var ask = new Button
            {
                Style = S("ToolbarButton"), Content = new TextBlock { Text = tidying ? "Asking threads…" : "Ask threads to tidy up", Style = S("Text12") },
                Padding = new Thickness(10, 3, 10, 3), Margin = new Thickness(0, 0, 8, 0), IsEnabled = !tidying,
                ToolTip = "Runs the weekly cleanup round now: each thread with Temp folders untouched for a week is woken in turn and asked to tidy them up",
            };
            ask.Click += async (_, _) =>
            {
                var round = tidyUp();
                Render();
                await round;
                Render();
            };
            DockPanel.SetDock(ask, Dock.Right);
            head.Children.Add(ask);
        }
        head.Children.Add(new TextBlock
        {
            VerticalAlignment = VerticalAlignment.Bottom, TextTrimming = TextTrimming.CharacterEllipsis,
            Foreground = error is not null ? B("dangerBrush") : B("mutedBrush"), Text = error ?? StatusLine(),
        });
        body.Children.Add(head);
        if (report is null) return;

        var forgotten = report.Threads.SelectMany(t => t.Scratch.Where(s => s.Forgotten).Select(s => (Owner: t.Thread.Name, Folder: s)))
            .Concat(report.Orphaned.Select(s => (Owner: "a deleted thread", Folder: s))).OrderByDescending(f => f.Folder.Bytes).ToList();
        if (forgotten.Count > 0) body.Children.Add(ForgottenSection(forgotten));

        body.Children.Add(OverviewPane.Heading("Threads"));
        var largest = report.Threads.Count > 0 ? report.Threads[0].Bytes : 1;
        foreach (var thread in showAll ? report.Threads : report.Threads.Take(FirstCards)) body.Children.Add(ThreadCard(thread, largest));
        if (!showAll && report.Threads.Count > FirstCards)
        {
            var more = new Button { Style = S("ToolbarButton"), Content = new TextBlock { Text = $"Show all {report.Threads.Count} threads", Style = S("Text12") }, Padding = new Thickness(10, 3, 10, 3), HorizontalAlignment = HorizontalAlignment.Left };
            more.Click += (_, _) => { showAll = true; Render(); };
            body.Children.Add(more);
        }
    }

    string StatusLine()
    {
        if (measuring) return "Measuring…";
        if (report is null) return "";
        var line = $"{ThreadFiles.Bytes(report.Bytes)} in {report.Threads.Count} threads · measured {report.MeasuredAt.ToLocalTime():HH:mm}";
        if (report.MovedBytes > 0)
            line += $" · {ThreadFiles.Bytes(report.MovedBytes)} moved out of transcripts"
                + (report.SavedBytes > 0 ? $", which are {ThreadFiles.Bytes(report.SavedBytes)} smaller for it" : "");
        return report.ForgottenBytes > 0 ? line + $" · {ThreadFiles.Bytes(report.ForgottenBytes)} in Temp folders that look forgotten" : line;
    }

    FrameworkElement ForgottenSection(List<(string Owner, ScratchFolder Folder)> folders)
    {
        var stack = new StackPanel { Margin = new Thickness(0, 0, 0, 16) };
        stack.Children.Add(OverviewPane.Heading("Temp folders that look forgotten"));
        var inner = new StackPanel();
        var intro = OverviewPane.Muted("Their thread is deleted, ended with the folder untouched for 3 days, or open with it untouched for 14 days. The weekly cleanup round asks their threads to tidy them up; a folder with a " + TempCleanup.KeepFile + " file in it is kept out.");
        intro.TextWrapping = TextWrapping.Wrap;
        intro.Margin = new Thickness(0, 0, 0, 4);
        inner.Children.Add(intro);
        foreach (var (owner, folder) in folders)
            inner.Children.Add(Row(folder.Path, $"{owner} · untouched {Untouched(folder.NewestUtc)}", ThreadFiles.Bytes(folder.Bytes)));
        stack.Children.Add(OverviewPane.Card(inner));
        return stack;
    }

    FrameworkElement ThreadCard(DiskThread thread, long largest)
    {
        var id = thread.Thread.SessionId;
        var open = expanded.Contains(id);
        var content = new StackPanel();
        var top = new DockPanel();
        var size = new TextBlock { Text = ThreadFiles.Bytes(thread.Bytes), FontSize = 13, FontWeight = FontWeights.SemiBold, Margin = new Thickness(12, 0, 0, 0) };
        DockPanel.SetDock(size, Dock.Right);
        top.Children.Add(size);
        var state = OverviewPane.Muted(thread.Thread.Lifecycle);
        state.Margin = new Thickness(8, 0, 0, 0);
        state.VerticalAlignment = VerticalAlignment.Center;
        var name = new TextBlock { Text = thread.Thread.Name, FontSize = 13, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis };
        var heading = new DockPanel();
        DockPanel.SetDock(state, Dock.Right);
        heading.Children.Add(state);
        heading.Children.Add(name);
        heading.HorizontalAlignment = HorizontalAlignment.Left;
        top.Children.Add(heading);
        content.Children.Add(top);
        var fill = new Border { Background = B("accentBrush"), HorizontalAlignment = HorizontalAlignment.Left, CornerRadius = new CornerRadius(3), Height = 6 };
        var track = new Grid { Margin = new Thickness(0, 8, 0, 8) };
        track.Children.Add(new Border { Height = 6, CornerRadius = new CornerRadius(3), Background = B("surface-2Brush") });
        track.Children.Add(fill);
        track.SizeChanged += (_, e) => fill.Width = e.NewSize.Width * thread.Bytes / Math.Max(1, largest);
        content.Children.Add(track);
        content.Children.Add(Breakdown(thread));
        if (open)
        {
            var places = new StackPanel { Margin = new Thickness(0, 8, 0, 0) };
            foreach (var group in thread.Files)
                places.Children.Add(Row(group.Path, $"{group.Name}{(group.Files > 1 ? $" · {group.Files} files" : "")}{MovedDetail(group)}", ThreadFiles.Bytes(group.Bytes)));
            foreach (var folder in thread.Scratch)
                places.Children.Add(Row(folder.Path, $"Temp folder · untouched {Untouched(folder.NewestUtc)}{(folder.Kept ? " · kept (" + TempCleanup.KeepFile + ")" : folder.Forgotten ? " · looks forgotten" : "")}", ThreadFiles.Bytes(folder.Bytes)));
            if (CanShow(id) && thread.Thread.Lifecycle == "open")
            {
                var show = new Button { Style = S("ToolbarButton"), Content = new TextBlock { Text = "Show thread", Style = S("Text12") }, Padding = new Thickness(10, 3, 10, 3), HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 6, 0, 0) };
                show.Click += (_, e) => { e.Handled = true; ThreadShown?.Invoke(id); };
                places.Children.Add(show);
            }
            if (MoveImages is { } move && thread.Files.Any(f => f.Name == "Transcript")) places.Children.Add(MoveImagesRow(thread.Thread, move));
            content.Children.Add(places);
        }
        var card = new Button
        {
            Content = content, Margin = new Thickness(0, 0, 0, 8), Padding = new Thickness(12, 10, 12, 10), HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Template = OverviewPane.CardTemplate(), Cursor = Cursors.Hand, ToolTip = open ? null : "Click for its files and folders",
        };
        AutomationProperties.SetName(card, $"{thread.Thread.Name}, {ThreadFiles.Bytes(thread.Bytes)}");
        card.Click += (_, _) =>
        {
            if (!expanded.Remove(id)) expanded.Add(id);
            Render();
        };
        return card;
    }

    /// <summary>"Move images out of the transcript", with what the last move did beside it.</summary>
    FrameworkElement MoveImagesRow(DiskThreadInfo thread, Func<DiskThreadInfo, Task<string>> move)
    {
        var id = thread.SessionId;
        var busy = moving.Contains(id);
        var can = !busy && CanMoveImages(thread);
        var row = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(0, 6, 0, 0) };
        var button = new Button
        {
            Style = S("ToolbarButton"), Content = new TextBlock { Text = busy ? "Moving…" : "Move the conversation before the last compaction out of the transcript", Style = S("Text12") },
            Padding = new Thickness(10, 3, 10, 3), IsEnabled = can,
            ToolTip = "Writes the images of the part before the last compaction to the thread's images folder, once each, and leaves a "
                + "reference in their place; that part's API request records and progress lines, which Claude Code drops at a "
                + "compaction anyway, go to a gzip file in its archive folder; tool outputs of 32K characters or more go to its outputs "
                + "folder, with their start and the file's name left behind. A resume never sends that part to the model, so the "
                + "thread works on as before. Reframe does this by itself for threads that do not run; this does it now.",
        };
        button.Click += async (_, e) =>
        {
            e.Handled = true;
            moving.Add(id);
            moveNotes.Remove(id);
            Render();
            try
            {
                moveNotes[id] = await move(thread);
            }
            catch (Exception ex)
            {
                // Any failure leaves the transcript as it was (TranscriptImages replaces it only once verified).
                moveNotes[id] = "Not moved: " + ex.Message;
            }
            moving.Remove(id);
            await RefreshAsync();
        };
        row.Children.Add(button);
        var note = moveNotes.TryGetValue(id, out var said) ? said : busy || can ? null : "End the thread first";
        if (note is not null)
            row.Children.Add(new TextBlock { Text = note, Style = S("Text12"), Foreground = B("mutedBrush"), VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(10, 0, 0, 0), TextWrapping = TextWrapping.Wrap });
        return row;
    }

    /// <summary>Where a thread's bytes are, one item per kind ("2.4 GB Transcript", "3.4 GB in 2 Temp folders, 1.1 GB
    /// forgotten"), the size first and brighter so the column of numbers reads at a glance.</summary>
    static FrameworkElement Breakdown(DiskThread thread)
    {
        var parts = thread.Files.GroupBy(f => f.Name).Select(g => (Size: ThreadFiles.Bytes(g.Sum(f => f.Bytes)),
            Label: g.Key + (g.Sum(f => f.Moved?.BytesSaved ?? 0) is > 0 and var saved ? $", transcript {ThreadFiles.Bytes(saved)} smaller" : ""))).ToList();
        if (thread.Scratch.Count > 0)
            parts.Add((ThreadFiles.Bytes(thread.Scratch.Sum(s => s.Bytes)), $"in {thread.Scratch.Count} Temp folder{(thread.Scratch.Count == 1 ? "" : "s")}"
                + (thread.ForgottenBytes > 0 ? $", {ThreadFiles.Bytes(thread.ForgottenBytes)} forgotten" : "")));
        var wrap = new WrapPanel();
        foreach (var (size, label) in parts)
        {
            var item = new TextBlock { FontSize = 12, Margin = new Thickness(0, 2, 18, 2) };
            item.Inlines.Add(new Run(size) { Foreground = B("textBrush"), FontWeight = FontWeights.SemiBold });
            item.Inlines.Add(new Run(" " + label) { Foreground = B("mutedBrush") });
            wrap.Children.Add(item);
        }
        return wrap;
    }

    /// <summary>For what was moved out of the transcript: what the moves did, and the list of what was moved.</summary>
    static string MovedDetail(ThreadFileGroup group)
    {
        if (!ThreadFiles.IsMoved(group)) return "";
        var list = $" · listed in {TranscriptImages.IndexFile}";
        var what = group.Name switch { ThreadFiles.MovedImages => "images moved", ThreadFiles.MovedOutputs => "tool outputs moved", ThreadFiles.MovedHistory => "lines moved (NTFS-compressed)", _ => "lines archived (gzip)" };
        if (group.Name == ThreadFiles.MovedOutputs) list = "";
        return group.Moved is { } m
            ? $" · {(group.Name == ThreadFiles.MovedImages ? m.Images : m.Lines):N0} {what} in {m.Moves} move{(m.Moves == 1 ? "" : "s")}, last {m.LastMoved.ToLocalTime():d MMM HH:mm}; the transcript is {ThreadFiles.Bytes(m.BytesSaved)} smaller{list}"
            : list;
    }

    static FrameworkElement Row(string path, string detail, string size)
    {
        var row = new DockPanel { Margin = new Thickness(0, 8, 0, 0) };
        var amount = new TextBlock { Text = size, FontSize = 12, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush"), Margin = new Thickness(12, 0, 0, 0), VerticalAlignment = VerticalAlignment.Top };
        DockPanel.SetDock(amount, Dock.Right);
        row.Children.Add(amount);
        var left = new StackPanel();
        left.Children.Add(new TextBox
        {
            Text = path, IsReadOnly = true, BorderThickness = new Thickness(0), Background = Brushes.Transparent, Padding = new Thickness(0),
            FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap,
        });
        var line = OverviewPane.Muted(detail);
        line.TextWrapping = TextWrapping.Wrap;
        left.Children.Add(line);
        row.Children.Add(left);
        return row;
    }

    static string Untouched(DateTime newestUtc)
    {
        var days = (DateTime.UtcNow - newestUtc).TotalDays;
        return days < 1 ? "today" : string.Create(CultureInfo.InvariantCulture, $"{Math.Floor(days):0} d");
    }
}
