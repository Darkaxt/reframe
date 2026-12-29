using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Descendant threads currently at work, shown above the message box and below the waiting cards.</summary>
sealed partial class ChatView
{
    const int ThreadTailBytes = 64 * 1024, ThreadTailMax = 256 * 1024;
    static readonly TimeSpan ThreadReadInterval = TimeSpan.FromSeconds(2);

    sealed record ThreadActionCache(string File, long Length, DateTime LastWriteUtc, string? Action, DateTimeOffset? Since);

    readonly Border workingThreads = new()
    {
        Visibility = Visibility.Collapsed,
        Margin = new Thickness(16, 0, 16, 6),
        Padding = new Thickness(10, 6, 10, 6),
        CornerRadius = new CornerRadius(10),
        BorderThickness = new Thickness(1),
    };
    readonly Dictionary<string, ThreadActionCache> threadActions = new(StringComparer.Ordinal);
    readonly List<TextBlock> threadTimes = [];
    string threadsShown = "";
    bool threadsExpanded;
    bool readingThreads;
    DateTime lastThreadReadUtc;

    /// <summary>For tests: locates a child thread's transcript by conversation id and whether it is Gemini.</summary>
    internal Func<string, bool, string?>? LocateThread { get; init; }
    /// <summary>For tests: how many times a child thread's transcript file was read.</summary>
    internal int ThreadReadCount { get; private set; }

    void InitThreads()
    {
        workingThreads.BorderBrush = B("borderBrush");
        workingThreads.Background = B("surfaceBrush");
        workingThreads.SizeChanged += (_, _) => FitThreads();
    }

    /// <summary>Called when any session's status, background work, or fold preference changes.</summary>
    public void ThreadsChanged()
    {
        if (IsVisible) ShowThreads();
    }

    bool ThreadsWindowMinimized() => Window.GetWindow(this)?.WindowState == System.Windows.WindowState.Minimized;

    void ShowThreads()
    {
        var list = thread.WorkingThreads();
        if (list.Count == 0)
        {
            workingThreads.Visibility = Visibility.Collapsed;
            workingThreads.Child = null;
            threadsShown = "";
            threadTimes.Clear();
            return;
        }
        var folded = thread.ThreadsFolded();
        var (shown, hidden) = folded ? ((IReadOnlyList<WorkingThread>)[], 0) : WorkingThreads.Visible(list, threadsExpanded);
        var now = DateTimeOffset.Now;
        var sigParts = new List<string> { folded ? "1" : "0", threadsExpanded ? "1" : "0", WorkingThreads.Summary(list) };
        foreach (var item in shown)
        {
            var (action, duration) = ResolveThreadAction(item, now);
            sigParts.Add(string.Join('\u0002', item.Id, item.Status, item.Provider ?? "", WorkingThreads.DisplayName(item), action ?? "", duration ?? ""));
        }
        var sig = string.Join('\u0001', sigParts);
        workingThreads.Visibility = Visibility.Visible;
        if (sig != threadsShown)
        {
            threadsShown = sig;
            BuildThreadsVisual(list, shown, hidden, folded, now);
        }
        if (!folded && IsVisible && !ThreadsWindowMinimized()) MaybeReadThreadActions(shown);
    }

    (string? Action, string? Duration) ResolveThreadAction(WorkingThread item, DateTimeOffset now)
    {
        if (item.Status == "background")
        {
            var dur = item.BackgroundSince is { } since && now - new DateTimeOffset(since, TimeSpan.Zero) is { Ticks: > 0 } took ? Span(took) : null;
            return (item.BackgroundLabel, dur);
        }
        if (threadActions.TryGetValue(item.Id, out var cached))
        {
            var dur = cached.Since is { } since && now - since is { Ticks: > 0 } took ? Span(took) : null;
            return (cached.Action, dur);
        }
        return (null, null);
    }

    void BuildThreadsVisual(IReadOnlyList<WorkingThread> list, IReadOnlyList<WorkingThread> shown, int hidden, bool folded, DateTimeOffset now)
    {
        threadTimes.Clear();
        var root = new StackPanel();
        var summary = WorkingThreads.Summary(list);
        var header = new Button
        {
            Style = S("BareButton"),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            ToolTip = folded ? "Show the threads at work" : "Fold to one line",
        };
        var headRow = new StackPanel { Orientation = Orientation.Horizontal };
        headRow.Children.Add(new TextBlock
        {
            Text = folded ? "\uE76C" : "\uE70D",
            FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"),
            FontSize = 10,
            Foreground = B("mutedBrush"),
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 1, 6, 0),
        });
        var summaryText = Text(summary, list.Any(t => t.Status == "waiting") ? "textBrush" : "mutedBrush", "Text12");
        if (list.Any(t => t.Status == "waiting")) summaryText.FontWeight = FontWeights.SemiBold;
        headRow.Children.Add(summaryText);
        header.Content = headRow;
        AutomationProperties.SetName(header, folded ? $"{summary}, folded, expand" : $"{summary}, fold");
        header.Click += (_, _) =>
        {
            thread.SetThreadsFolded(!folded);
            ShowThreads();
        };
        root.Children.Add(header);

        if (!folded)
        {
            var rowsPanel = new StackPanel { Margin = new Thickness(0, 4, 0, 0) };
            foreach (var item in shown) rowsPanel.Children.Add(ThreadRow(item, now));
            if (threadsExpanded && shown.Count > WorkingThreads.MaxVisible)
                root.Children.Add(new ScrollViewer { MaxHeight = 220, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = rowsPanel });
            else
                root.Children.Add(rowsPanel);

            if (hidden > 0)
            {
                var more = new Button
                {
                    Style = S("BareButton"),
                    Margin = new Thickness(0, 4, 0, 0),
                    Content = Text($"{hidden} more", "mutedBrush", "Text12"),
                    ToolTip = "Show all threads at work",
                };
                AutomationProperties.SetName(more, $"Show {hidden} more threads at work");
                more.Click += (_, _) => { threadsExpanded = true; ShowThreads(); };
                root.Children.Add(more);
            }
            else if (threadsExpanded && list.Count > WorkingThreads.MaxVisible)
            {
                var less = new Button
                {
                    Style = S("BareButton"),
                    Margin = new Thickness(0, 4, 0, 0),
                    Content = Text("Show fewer", "mutedBrush", "Text12"),
                };
                AutomationProperties.SetName(less, "Show fewer threads at work");
                less.Click += (_, _) => { threadsExpanded = false; ShowThreads(); };
                root.Children.Add(less);
            }
        }
        workingThreads.Child = root;
        FitThreads();
    }

    Button ThreadRow(WorkingThread item, DateTimeOffset now)
    {
        var (action, duration) = ResolveThreadAction(item, now);
        var dock = new DockPanel { LastChildFill = true };

        var dot = new StatusDot { Status = item.Status, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 6, 0) };
        DockPanel.SetDock(dot, Dock.Left);
        dock.Children.Add(dot);

        var stateWord = Text(WorkingThreads.StatusWord(item.Status), item.Status == "waiting" ? "textBrush" : "mutedBrush", "Text12");
        if (item.Status == "waiting") stateWord.FontWeight = FontWeights.SemiBold;
        stateWord.VerticalAlignment = VerticalAlignment.Center;
        stateWord.Margin = new Thickness(0, 0, 8, 0);
        DockPanel.SetDock(stateWord, Dock.Left);
        dock.Children.Add(stateWord);

        var provider = ProviderMark(item.Provider);
        provider.Margin = new Thickness(0, 0, 8, 0);
        DockPanel.SetDock(provider, Dock.Left);
        dock.Children.Add(provider);

        if (!string.IsNullOrEmpty(duration))
        {
            var time = Text(duration, "mutedBrush", "Text12");
            time.VerticalAlignment = VerticalAlignment.Center;
            time.Margin = new Thickness(10, 0, 0, 0);
            DockPanel.SetDock(time, Dock.Right);
            dock.Children.Add(time);
            threadTimes.Add(time);
        }

        var name = Text(WorkingThreads.DisplayName(item), "textBrush", "Text12");
        name.FontWeight = FontWeights.SemiBold;
        name.VerticalAlignment = VerticalAlignment.Center;
        name.Margin = new Thickness(0, 0, 10, 0);
        DockPanel.SetDock(name, Dock.Left);
        dock.Children.Add(name);

        var actionBlock = Text(action ?? "", "mutedBrush", "Text12");
        actionBlock.VerticalAlignment = VerticalAlignment.Center;
        actionBlock.TextTrimming = TextTrimming.CharacterEllipsis;
        dock.Children.Add(actionBlock);

        var button = new Button
        {
            Style = S("BareButton"),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Padding = new Thickness(2, 3, 2, 3),
            Content = dock,
            ToolTip = $"Jump to {WorkingThreads.DisplayName(item)}",
        };
        var id = item.Id;
        AutomationProperties.SetName(button, WorkingThreads.AccessibleName(item, action, duration));
        button.Click += (_, _) => thread.ShowThread(id);
        return button;
    }

    static FrameworkElement ProviderMark(string? provider)
    {
        FrameworkElement icon = provider switch
        {
            "chatgpt" => new VectorIcon { Kind = "chatgpt", Size = 14, Foreground = B("providerChatgptBrush") },
            "anthropic" => new VectorIcon { Kind = "anthropic", Size = 14, Foreground = B("providerAnthropicBrush") },
            "gemini" => new VectorIcon { Kind = "gemini", Size = 14, Foreground = B("providerGeminiBrush") },
            _ => new TextBlock { Text = "?", FontSize = 11, Foreground = B("providerUnknownBrush"), HorizontalAlignment = HorizontalAlignment.Center },
        };
        icon.VerticalAlignment = VerticalAlignment.Center;
        return icon;
    }

    /// <summary>In a narrow tile the time goes first, then the action is cut; the name and the state stay.</summary>
    void FitThreads()
    {
        var narrow = workingThreads.ActualWidth is > 0 and < 420;
        var vis = narrow ? Visibility.Collapsed : Visibility.Visible;
        foreach (var time in threadTimes) time.Visibility = vis;
    }

    async void MaybeReadThreadActions(IReadOnlyList<WorkingThread> shown)
    {
        if (readingThreads) return;
        var nowUtc = DateTime.UtcNow;
        if (nowUtc - lastThreadReadUtc < ThreadReadInterval) return;
        var targets = shown.Where(t => t.Status != "background" && !string.IsNullOrEmpty(t.ConversationId)).ToList();
        if (targets.Count == 0) return;

        readingThreads = true;
        lastThreadReadUtc = nowUtc;
        var snapshot = new Dictionary<string, ThreadActionCache>(threadActions, StringComparer.Ordinal);
        var locate = LocateThread ?? ((convId, gemini) => Locate is not null ? Locate(convId) : FileOfConversation(convId, gemini));
        try
        {
            var updates = await Task.Run(() => ReadThreadTails(targets, snapshot, locate));
            if (updates.Count == 0) return;
            foreach (var (id, cache) in updates)
            {
                threadActions[id] = cache;
                ThreadReadCount++;
            }
            if (IsVisible && !ThreadsWindowMinimized()) ShowThreads();
        }
        finally { readingThreads = false; }
    }

    static List<(string Id, ThreadActionCache Cache)> ReadThreadTails(
        List<WorkingThread> targets,
        Dictionary<string, ThreadActionCache> snapshot,
        Func<string, bool, string?> locate)
    {
        var results = new List<(string, ThreadActionCache)>();
        foreach (var item in targets)
        {
            try
            {
                var file = snapshot.TryGetValue(item.Id, out var prev) && File.Exists(prev.File)
                    ? prev.File
                    : locate(item.ConversationId, item.Provider == "gemini");
                if (string.IsNullOrEmpty(file) || !File.Exists(file)) continue;
                var info = new FileInfo(file);
                if (prev is not null && prev.File == file && prev.Length == info.Length && prev.LastWriteUtc == info.LastWriteTimeUtc)
                    continue;
                using var stream = TranscriptHistory.Open(file);
                var end = TranscriptReader.LineStart(stream, stream.Length, ThreadTailMax);
                if (end < 0) continue;
                var window = TranscriptWindow.LoadEnd(stream, Math.Max(0, end - ThreadTailBytes), end, whole: false, step: ThreadTailBytes, most: ThreadTailMax, quick: true);
                if (window is null) continue;
                var built = ChatTurns.Build(window.Model.Items);
                var last = built.Count > 0 ? built[^1] : null;
                var action = WorkingThreads.CurrentAction(last);
                var since = At(last?.Ask?.Timestamp);
                results.Add((item.Id, new ThreadActionCache(file, info.Length, info.LastWriteTimeUtc, action, since)));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        }
        return results;
    }
}
