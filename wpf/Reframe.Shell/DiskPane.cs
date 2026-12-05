using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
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
        return report.ForgottenBytes > 0 ? line + $" · {ThreadFiles.Bytes(report.ForgottenBytes)} in Temp folders that look forgotten" : line;
    }

    FrameworkElement ForgottenSection(List<(string Owner, ScratchFolder Folder)> folders)
    {
        var stack = new StackPanel { Margin = new Thickness(0, 0, 0, 16) };
        stack.Children.Add(OverviewPane.Heading("Temp folders that look forgotten"));
        var inner = new StackPanel();
        inner.Children.Add(OverviewPane.Muted("Their thread is deleted, ended with the folder untouched for 3 days, or open with it untouched for 14 days. The weekly cleanup round asks their threads to tidy them up; a folder with a " + TempCleanup.KeepFile + " file in it is kept out.", 11));
        foreach (var (owner, folder) in folders)
            inner.Children.Add(Row(folder.Path, $"{ThreadFiles.Bytes(folder.Bytes)} · {owner} · untouched {Untouched(folder.NewestUtc)}"));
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
        top.Children.Add(new TextBlock { Text = thread.Thread.Name, FontSize = 13, FontWeight = FontWeights.SemiBold, Foreground = B("textBrush"), TextTrimming = TextTrimming.CharacterEllipsis });
        content.Children.Add(top);
        var fill = new Border { Background = B("accentBrush"), HorizontalAlignment = HorizontalAlignment.Left, CornerRadius = new CornerRadius(2), Height = 4 };
        var track = new Grid { Margin = new Thickness(0, 6, 0, 6) };
        track.Children.Add(new Border { Height = 4, CornerRadius = new CornerRadius(2), Background = B("surface-2Brush") });
        track.Children.Add(fill);
        track.SizeChanged += (_, e) => fill.Width = e.NewSize.Width * thread.Bytes / Math.Max(1, largest);
        content.Children.Add(track);
        content.Children.Add(OverviewPane.Muted($"{thread.Thread.Lifecycle} · {Breakdown(thread)}", 11));
        if (open)
        {
            var places = new StackPanel { Margin = new Thickness(0, 8, 0, 0) };
            foreach (var group in thread.Files)
                places.Children.Add(Row(group.Path, $"{group.Name} · {ThreadFiles.Bytes(group.Bytes)}{(group.Files > 1 ? $" in {group.Files} files" : "")}"));
            foreach (var folder in thread.Scratch)
                places.Children.Add(Row(folder.Path, $"Temp folder · {ThreadFiles.Bytes(folder.Bytes)} · untouched {Untouched(folder.NewestUtc)}{(folder.Kept ? " · kept (" + TempCleanup.KeepFile + ")" : folder.Forgotten ? " · looks forgotten" : "")}"));
            if (CanShow(id) && thread.Thread.Lifecycle == "open")
            {
                var show = new Button { Style = S("ToolbarButton"), Content = new TextBlock { Text = "Show thread", Style = S("Text12") }, Padding = new Thickness(10, 3, 10, 3), HorizontalAlignment = HorizontalAlignment.Left, Margin = new Thickness(0, 6, 0, 0) };
                show.Click += (_, e) => { e.Handled = true; ThreadShown?.Invoke(id); };
                places.Children.Add(show);
            }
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

    /// <summary>"Transcript 1.2 GB · Temporary files 3 MB · 2 Temp folders 3.4 GB (1.1 GB forgotten)".</summary>
    static string Breakdown(DiskThread thread)
    {
        var parts = thread.Files.GroupBy(f => f.Name).Select(g => $"{g.Key} {ThreadFiles.Bytes(g.Sum(f => f.Bytes))}").ToList();
        if (thread.Scratch.Count > 0)
        {
            var scratch = $"{thread.Scratch.Count} Temp folder{(thread.Scratch.Count == 1 ? "" : "s")} {ThreadFiles.Bytes(thread.Scratch.Sum(s => s.Bytes))}";
            if (thread.ForgottenBytes > 0) scratch += $" ({ThreadFiles.Bytes(thread.ForgottenBytes)} forgotten)";
            parts.Add(scratch);
        }
        return string.Join(" · ", parts);
    }

    static FrameworkElement Row(string path, string detail)
    {
        var row = new StackPanel { Margin = new Thickness(0, 6, 0, 0) };
        row.Children.Add(new TextBox
        {
            Text = path, IsReadOnly = true, BorderThickness = new Thickness(0), Background = Brushes.Transparent, Padding = new Thickness(0),
            FontSize = 12, Foreground = B("textBrush"), TextWrapping = TextWrapping.Wrap,
        });
        row.Children.Add(OverviewPane.Muted(detail, 11));
        return row;
    }

    static string Untouched(DateTime newestUtc)
    {
        var days = (DateTime.UtcNow - newestUtc).TotalDays;
        return days < 1 ? "today" : string.Create(CultureInfo.InvariantCulture, $"{Math.Floor(days):0} d");
    }
}
