using System.IO;
using System.Text;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Descendant threads at work and this thread's own running shells/monitors, shown above the message box and below the waiting cards.</summary>
sealed partial class ChatView
{
    const int ThreadTailBytes = 64 * 1024, ThreadTailMax = 256 * 1024;
    const int OutputTailBytes = 16 * 1024, OutputMaxLines = 24;
    static readonly TimeSpan ThreadReadInterval = TimeSpan.FromSeconds(2);

    sealed record ThreadActionCache(string File, long Length, DateTime LastWriteUtc, string? Action, DateTimeOffset? Since);
    sealed record OutputTailCache(string File, long Length, DateTime LastWriteUtc, string Text, bool Existed);
    sealed record ThreadRowRefs(Button Button, TextBlock Time, TextBlock Action);
    sealed record RunningRowRefs(Button Button, TextBlock Time, TextBlock? Output);

    readonly Border workingThreads = new()
    {
        Visibility = Visibility.Collapsed,
        Margin = new Thickness(16, 0, 31, 6),
        Padding = new Thickness(10, 6, 10, 6),
        CornerRadius = new CornerRadius(10),
        BorderThickness = new Thickness(1),
    };
    readonly Dictionary<(string Id, string ConversationId), ThreadActionCache> threadActions = [];
    readonly Dictionary<string, OutputTailCache> runningOutputs = new(StringComparer.Ordinal);
    readonly HashSet<string> openRunning = new(StringComparer.Ordinal);
    readonly Dictionary<string, ThreadRowRefs> threadRowRefs = new(StringComparer.Ordinal);
    readonly Dictionary<string, RunningRowRefs> runningRowRefs = new(StringComparer.Ordinal);
    readonly List<TextBlock> threadTimes = [];
    ScrollViewer? threadsScroll;
    Window? watchedWindow;
    string threadsShown = "";
    bool threadsExpanded;
    bool readingThreads;
    bool readingOutputs;
    DateTime lastThreadReadUtc;
    DateTime lastOutputReadUtc;

    /// <summary>For tests: locates a child thread's transcript by conversation id and whether it is Gemini.</summary>
    internal Func<string, bool, string?>? LocateThread { get; set; }
    /// <summary>For tests: how many times a child thread's transcript file was read.</summary>
    internal int ThreadReadCount { get; private set; }
    /// <summary>For tests: how many times an open running output file was read.</summary>
    internal int OutputReadCount { get; private set; }

    void InitThreads()
    {
        workingThreads.BorderBrush = B("borderBrush");
        workingThreads.Background = B("surfaceBrush");
        workingThreads.SizeChanged += (_, _) => FitThreads();
        Loaded += (_, _) => AttachWindowState();
        Unloaded += (_, _) => DetachWindowState();
    }

    void AttachWindowState()
    {
        var win = Window.GetWindow(this);
        if (ReferenceEquals(win, watchedWindow)) return;
        DetachWindowState();
        watchedWindow = win;
        if (watchedWindow is not null) watchedWindow.StateChanged += OnWindowStateChanged;
    }

    void DetachWindowState()
    {
        if (watchedWindow is not null) watchedWindow.StateChanged -= OnWindowStateChanged;
        watchedWindow = null;
    }

    void OnWindowStateChanged(object? sender, EventArgs e)
    {
        if (IsVisible && !ThreadsWindowMinimized()) ShowThreads();
    }

    /// <summary>Called when any session's status, background work, running work, or fold preference changes.</summary>
    public void ThreadsChanged()
    {
        if (!IsVisible) return;
        ShowThreads();
        RefreshSide();
    }

    /// <summary>Opens a running item in place in the strip above the message box (called from the right column's Running section).</summary>
    void OpenRunningItem(string id)
    {
        if (thread.ThreadsFolded()) thread.SetThreadsFolded(false);
        threadsExpanded = true;
        openRunning.Add(id);
        lastOutputReadUtc = DateTime.MinValue;
        ShowThreads();
    }

    bool ThreadsWindowMinimized() => Window.GetWindow(this)?.WindowState == System.Windows.WindowState.Minimized;

    void TrimCaches(IReadOnlyList<WorkingThread> list, IReadOnlyList<RunningWork> running)
    {
        var activeThreads = list.Select(t => (t.Id, t.ConversationId)).ToHashSet();
        foreach (var key in threadActions.Keys.Where(k => !activeThreads.Contains(k)).ToList())
            threadActions.Remove(key);
        var activeRunning = running.Select(r => r.Id).ToHashSet(StringComparer.Ordinal);
        openRunning.RemoveWhere(id => !activeRunning.Contains(id));
        foreach (var id in runningOutputs.Keys.Where(id => !activeRunning.Contains(id)).ToList())
            runningOutputs.Remove(id);
    }

    void ShowThreads()
    {
        var list = thread.WorkingThreads();
        var running = thread.RunningWork();
        var paused = thread.PausedBelow();
        TrimCaches(list, running);
        if (list.Count == 0 && running.Count == 0 && paused == 0)
        {
            workingThreads.Visibility = Visibility.Collapsed;
            workingThreads.Child = null;
            threadsScroll = null;
            threadsShown = "";
            threadTimes.Clear();
            threadRowRefs.Clear();
            runningRowRefs.Clear();
            return;
        }
        var folded = thread.ThreadsFolded();
        var (shownThreads, shownRunning, hidden) = folded
            ? ((IReadOnlyList<WorkingThread>)[], (IReadOnlyList<RunningWork>)[], 0)
            : WorkingThreads.VisibleCombined(list, running, threadsExpanded);
        var now = DateTimeOffset.Now;
        var summary = WorkingThreads.Summary(list, running, paused);
        // Times and live output text are updated in place so ticking clocks and growing logs never rebuild the strip.
        var sigParts = new List<string> { folded ? "1" : "0", threadsExpanded ? "1" : "0", summary };
        foreach (var item in shownThreads)
            sigParts.Add(string.Join('\u0002', "T", item.Id, item.Status, item.Provider ?? "", WorkingThreads.DisplayName(item)));
        foreach (var item in shownRunning)
            sigParts.Add(string.Join('\u0002', "R", item.Id, item.Kind, item.Name, openRunning.Contains(item.Id) ? "1" : "0"));
        var sig = string.Join('\u0001', sigParts);
        workingThreads.Visibility = Visibility.Visible;
        if (sig != threadsShown)
        {
            var focusedKey = FocusedRowKey();
            var scrollOffset = threadsScroll?.VerticalOffset ?? 0;
            threadsShown = sig;
            BuildThreadsVisual(list, running, shownThreads, shownRunning, hidden, folded, summary, now);
            if (threadsScroll is not null && scrollOffset > 0) threadsScroll.ScrollToVerticalOffset(scrollOffset);
            RestoreRowFocus(focusedKey);
        }
        else if (!folded)
        {
            UpdateThreadsInPlace(shownThreads, shownRunning, now);
        }
        if (!folded && IsVisible && !ThreadsWindowMinimized())
        {
            MaybeReadThreadActions(shownThreads);
            MaybeReadRunningOutputs(shownRunning);
        }
    }

    string? FocusedRowKey()
    {
        if (Keyboard.FocusedElement is not DependencyObject focused) return null;
        foreach (var (id, r) in threadRowRefs) if (ReferenceEquals(r.Button, focused)) return "T:" + id;
        foreach (var (id, r) in runningRowRefs) if (ReferenceEquals(r.Button, focused)) return "R:" + id;
        return null;
    }

    void RestoreRowFocus(string? key)
    {
        if (key is null) return;
        if (key.StartsWith("T:", StringComparison.Ordinal) && threadRowRefs.TryGetValue(key[2..], out var tr)) tr.Button.Focus();
        else if (key.StartsWith("R:", StringComparison.Ordinal) && runningRowRefs.TryGetValue(key[2..], out var rr)) rr.Button.Focus();
    }

    void UpdateThreadsInPlace(IReadOnlyList<WorkingThread> shownThreads, IReadOnlyList<RunningWork> shownRunning, DateTimeOffset now)
    {
        var narrow = workingThreads.ActualWidth is > 0 and < 420;
        foreach (var item in shownThreads)
        {
            if (!threadRowRefs.TryGetValue(item.Id, out var refs)) continue;
            var (action, duration) = ResolveThreadAction(item, now);
            SetText(refs.Action, action ?? "");
            SetText(refs.Time, duration ?? "");
            refs.Time.Visibility = narrow || string.IsNullOrEmpty(duration) ? Visibility.Collapsed : Visibility.Visible;
            AutomationProperties.SetName(refs.Button, WorkingThreads.AccessibleName(item, action, duration));
        }
        foreach (var item in shownRunning)
        {
            if (!runningRowRefs.TryGetValue(item.Id, out var refs)) continue;
            var (duration, until) = RunningTimes(item, now);
            var timeText = string.Join(" · ", new[] { duration, until }.OfType<string>());
            SetText(refs.Time, timeText);
            refs.Time.Visibility = narrow || string.IsNullOrEmpty(timeText) ? Visibility.Collapsed : Visibility.Visible;
            AutomationProperties.SetName(refs.Button, WorkingThreads.AccessibleName(item, duration, until));
            if (refs.Output is not null) SetText(refs.Output, RunningOutputText(item));
        }
    }

    (string? Action, string? Duration) ResolveThreadAction(WorkingThread item, DateTimeOffset now)
    {
        if (item.Status is "background" or "scheduled" or "ended")
        {
            var dur = item.BackgroundSince is { } since && now - new DateTimeOffset(since, TimeSpan.Zero) is { Ticks: > 0 } took ? Span(took) : null;
            return (item.BackgroundLabel, dur);
        }
        if (threadActions.TryGetValue((item.Id, item.ConversationId), out var cached))
        {
            var dur = cached.Since is { } since && now - since is { Ticks: > 0 } took ? Span(took) : null;
            return (cached.Action, dur);
        }
        return (null, null);
    }

    static (string? Duration, string? Until) RunningTimes(RunningWork item, DateTimeOffset now)
    {
        var dur = now - item.Since is { Ticks: > 0 } took ? Span(took) : null;
        var until = item.Until is { } u && u - now is { Ticks: > 0 } left ? "ends in " + Span(left) : null;
        return (dur, until);
    }

    string RunningOutputText(RunningWork item)
    {
        if (string.IsNullOrEmpty(item.OutputPath)) return "Its output is not kept in a file.";
        if (runningOutputs.TryGetValue(item.Id, out var cached)) return cached.Text;
        return "No output yet.";
    }

    void BuildThreadsVisual(
        IReadOnlyList<WorkingThread> list,
        IReadOnlyList<RunningWork> running,
        IReadOnlyList<WorkingThread> shownThreads,
        IReadOnlyList<RunningWork> shownRunning,
        int hidden,
        bool folded,
        string summary,
        DateTimeOffset now)
    {
        threadTimes.Clear();
        threadRowRefs.Clear();
        runningRowRefs.Clear();
        threadsScroll = null;
        if (list.Count == 0 && running.Count == 0)
        {
            // Only paused threads: a line with nothing to fold.
            workingThreads.Child = Text(summary, "mutedBrush", "Text12");
            return;
        }
        var root = new StackPanel();
        var header = new Button
        {
            Style = S("BareButton"),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            ToolTip = folded ? "Show what is running" : "Fold to one line",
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
            foreach (var item in shownThreads) rowsPanel.Children.Add(ThreadRow(item, now));
            foreach (var item in shownRunning) rowsPanel.Children.Add(RunningRow(item, now));
            var totalShown = shownThreads.Count + shownRunning.Count;
            if ((threadsExpanded && totalShown > WorkingThreads.MaxVisible) || openRunning.Count > 0)
            {
                threadsScroll = new ScrollViewer { MaxHeight = 260, VerticalScrollBarVisibility = ScrollBarVisibility.Auto, Content = rowsPanel };
                root.Children.Add(threadsScroll);
            }
            else
                root.Children.Add(rowsPanel);

            var totalAll = list.Count + running.Count;
            if (hidden > 0)
            {
                var hiddenThreads = list.Skip(shownThreads.Count).ToList();
                var hiddenRunning = running.Skip(shownRunning.Count).ToList();
                var moreText = WorkingThreads.HiddenSummary(hiddenThreads, hiddenRunning);
                var more = new Button
                {
                    Style = S("BareButton"),
                    Margin = new Thickness(0, 4, 0, 0),
                    Content = Text(moreText, "mutedBrush", "Text12"),
                    ToolTip = "Show all",
                };
                AutomationProperties.SetName(more, $"Show {moreText}");
                more.Click += (_, _) => { threadsExpanded = true; ShowThreads(); };
                root.Children.Add(more);
            }
            else if (threadsExpanded && totalAll > WorkingThreads.MaxVisible)
            {
                var less = new Button
                {
                    Style = S("BareButton"),
                    Margin = new Thickness(0, 4, 0, 0),
                    Content = Text("Show fewer", "mutedBrush", "Text12"),
                };
                AutomationProperties.SetName(less, "Show fewer");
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

        var time = Text(duration ?? "", "mutedBrush", "Text12");
        time.VerticalAlignment = VerticalAlignment.Center;
        time.Margin = new Thickness(10, 0, 0, 0);
        time.Visibility = string.IsNullOrEmpty(duration) ? Visibility.Collapsed : Visibility.Visible;
        DockPanel.SetDock(time, Dock.Right);
        dock.Children.Add(time);
        threadTimes.Add(time);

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
        threadRowRefs[id] = new ThreadRowRefs(button, time, actionBlock);
        return button;
    }

    FrameworkElement RunningRow(RunningWork item, DateTimeOffset now)
    {
        var (duration, until) = RunningTimes(item, now);
        var isOpen = openRunning.Contains(item.Id);
        var dock = new DockPanel { LastChildFill = true };

        var glyph = new TextBlock
        {
            Text = item.Kind switch { RunningKind.Shell => "\uE756", RunningKind.Monitor => "\uE7B3", RunningKind.Agent => "\uE77B", _ => "\uE713" },
            FontFamily = new FontFamily("Segoe Fluent Icons, Segoe MDL2 Assets"),
            FontSize = 12,
            Foreground = B("mutedBrush"),
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 6, 0),
        };
        DockPanel.SetDock(glyph, Dock.Left);
        dock.Children.Add(glyph);

        var kindWord = Text(WorkingThreads.KindWord(item.Kind), "mutedBrush", "Text12");
        kindWord.VerticalAlignment = VerticalAlignment.Center;
        kindWord.Margin = new Thickness(0, 0, 8, 0);
        DockPanel.SetDock(kindWord, Dock.Left);
        dock.Children.Add(kindWord);

        var timeText = string.Join(" · ", new[] { duration, until }.OfType<string>());
        var time = Text(timeText, "mutedBrush", "Text12");
        time.VerticalAlignment = VerticalAlignment.Center;
        time.Margin = new Thickness(10, 0, 0, 0);
        time.Visibility = string.IsNullOrEmpty(timeText) ? Visibility.Collapsed : Visibility.Visible;
        DockPanel.SetDock(time, Dock.Right);
        dock.Children.Add(time);
        threadTimes.Add(time);

        var name = Text(item.Name, "textBrush", "Text12");
        name.FontWeight = FontWeights.SemiBold;
        name.VerticalAlignment = VerticalAlignment.Center;
        name.TextTrimming = TextTrimming.CharacterEllipsis;
        dock.Children.Add(name);

        var button = new Button
        {
            Style = S("BareButton"),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Padding = new Thickness(2, 3, 2, 3),
            Content = dock,
            ToolTip = isOpen ? "Close details" : "Show command and output",
        };
        var id = item.Id;
        AutomationProperties.SetName(button, WorkingThreads.AccessibleName(item, duration, until));
        button.Click += (_, _) =>
        {
            if (!openRunning.Add(id)) openRunning.Remove(id);
            else lastOutputReadUtc = DateTime.MinValue;
            ShowThreads();
        };
        if (!isOpen)
        {
            runningRowRefs[id] = new RunningRowRefs(button, time, null);
            return button;
        }

        var (detail, outputBlock) = RunningDetail(item);
        runningRowRefs[id] = new RunningRowRefs(button, time, outputBlock);
        var panel = new StackPanel();
        panel.Children.Add(button);
        panel.Children.Add(detail);
        return panel;
    }

    (Border Detail, TextBlock Output) RunningDetail(RunningWork item)
    {
        var body = new StackPanel();
        if (!string.IsNullOrWhiteSpace(item.Command))
        {
            var cmd = new TextBlock
            {
                Text = item.Command,
                FontFamily = new FontFamily("Cascadia Mono, Consolas, Courier New"),
                FontSize = 11.5,
                Foreground = B("textBrush"),
                TextWrapping = TextWrapping.Wrap,
                Margin = new Thickness(0, 0, 0, 6),
            };
            body.Children.Add(cmd);
        }
        var outputBlock = new TextBlock
        {
            Text = RunningOutputText(item),
            FontFamily = new FontFamily("Cascadia Mono, Consolas, Courier New"),
            FontSize = 11,
            Foreground = B("mutedBrush"),
            TextWrapping = TextWrapping.Wrap,
        };
        body.Children.Add(outputBlock);
        if (FindStartingCall(item) is { } call)
        {
            var jump = new Button
            {
                Style = S("BareButton"),
                Margin = new Thickness(0, 6, 0, 0),
                Content = Text("Show where it started", "textBrush", "Text12"),
            };
            AutomationProperties.SetName(jump, $"Show where {item.Name} started");
            jump.Click += (_, _) => ShowCall(call);
            body.Children.Add(jump);
        }
        var border = new Border
        {
            Margin = new Thickness(18, 2, 0, 6),
            Padding = new Thickness(8, 6, 8, 6),
            CornerRadius = new CornerRadius(6),
            Background = B("terminalBrush"),
            BorderBrush = B("borderBrush"),
            BorderThickness = new Thickness(1),
            Child = body,
        };
        return (border, outputBlock);
    }

    /// <summary>Finds the tool call that started <paramref name="item"/>: task id in call id or result (first match, whole word),
    /// then output path in result, then the newest call matching its command at or before <see cref="RunningWork.Since"/>.</summary>
    internal ToolCallItem? FindStartingCall(RunningWork item) => FindStartingCall(turns, item);

    internal static ToolCallItem? FindStartingCall(IReadOnlyList<ChatTurn> turns, RunningWork item)
    {
        if (!string.IsNullOrEmpty(item.Id))
            foreach (var turn in turns)
                foreach (var call in turn.Calls)
                    if (call.Id == item.Id || (call.Result is { } res && ContainsWord(res, item.Id))) return call;

        if (!string.IsNullOrEmpty(item.OutputPath))
            foreach (var turn in turns)
                foreach (var call in turn.Calls)
                    if (call.Result is { } res && res.Contains(item.OutputPath, StringComparison.OrdinalIgnoreCase)) return call;

        if (!string.IsNullOrEmpty(item.Command))
        {
            for (var ti = turns.Count - 1; ti >= 0; ti--)
            {
                var turn = turns[ti];
                if (At(turn.Ask?.Timestamp) is { } asked && asked > item.Since) continue;
                var calls = turn.Calls.ToList();
                for (var ci = calls.Count - 1; ci >= 0; ci--)
                    if (calls[ci].Input.Contains(item.Command, StringComparison.Ordinal)) return calls[ci];
            }
        }
        return null;
    }

    static bool ContainsWord(string text, string word)
    {
        static bool WordChar(char c) => char.IsLetterOrDigit(c) || c is '_' or '-';
        var i = 0;
        while ((i = text.IndexOf(word, i, StringComparison.Ordinal)) >= 0)
        {
            var beforeOk = i == 0 || !WordChar(text[i - 1]);
            var after = i + word.Length;
            var afterOk = after == text.Length || !WordChar(text[after]);
            if (beforeOk && afterOk) return true;
            i = after;
        }
        return false;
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
        foreach (var time in threadTimes)
            time.Visibility = narrow || string.IsNullOrEmpty(time.Text) ? Visibility.Collapsed : Visibility.Visible;
    }

    async void MaybeReadThreadActions(IReadOnlyList<WorkingThread> shown)
    {
        if (readingThreads) return;
        var nowUtc = DateTime.UtcNow;
        if (nowUtc - lastThreadReadUtc < ThreadReadInterval) return;
        var targets = shown.Where(t => t.Status is not ("background" or "scheduled" or "ended") && !string.IsNullOrEmpty(t.ConversationId)).ToList();
        if (targets.Count == 0) return;

        readingThreads = true;
        lastThreadReadUtc = nowUtc;
        var snapshot = new Dictionary<(string Id, string ConversationId), ThreadActionCache>(threadActions);
        var locate = LocateThread ?? ((convId, gemini) => Locate is not null ? Locate(convId) : FileOfConversation(convId, gemini));
        try
        {
            var updates = await Task.Run(() => ReadThreadTails(targets, snapshot, locate));
            if (updates.Count == 0) return;
            var current = thread.WorkingThreads().Select(t => (t.Id, t.ConversationId)).ToHashSet();
            var changed = false;
            foreach (var (key, cache) in updates)
            {
                if (cache is null)
                {
                    if (threadActions.Remove(key)) changed = true;
                }
                else if (current.Contains(key))
                {
                    threadActions[key] = cache;
                    ThreadReadCount++;
                    changed = true;
                }
            }
            if (changed && IsVisible && !ThreadsWindowMinimized()) ShowThreads();
        }
        finally { readingThreads = false; }
    }

    async void MaybeReadRunningOutputs(IReadOnlyList<RunningWork> shown)
    {
        if (readingOutputs || openRunning.Count == 0) return;
        var nowUtc = DateTime.UtcNow;
        if (nowUtc - lastOutputReadUtc < ThreadReadInterval) return;
        var targets = shown.Where(r => openRunning.Contains(r.Id) && !string.IsNullOrEmpty(r.OutputPath)).ToList();
        if (targets.Count == 0) return;

        readingOutputs = true;
        lastOutputReadUtc = nowUtc;
        var snapshot = new Dictionary<string, OutputTailCache>(runningOutputs, StringComparer.Ordinal);
        try
        {
            var updates = await Task.Run(() => ReadOutputTails(targets, snapshot));
            if (updates.Count == 0) return;
            foreach (var (id, cache) in updates)
            {
                runningOutputs[id] = cache;
                OutputReadCount++;
            }
            if (IsVisible && !ThreadsWindowMinimized()) ShowThreads();
        }
        finally { readingOutputs = false; }
    }

    const int OutputMaxLineChars = 2000;

    internal static string DecodeTailBytes(byte[] buf, int length, bool startedInsideFile)
    {
        var offset = 0;
        if (startedInsideFile)
        {
            var nl = Array.IndexOf(buf, (byte)'\n', 0, length);
            if (nl >= 0) offset = nl + 1;
            else while (offset < length && (buf[offset] & 0xC0) == 0x80) offset++;
        }
        if (offset >= length) return "";
        var text = Encoding.UTF8.GetString(buf, offset, length - offset).Replace("\r\n", "\n").TrimEnd('\n');
        var rawLines = text.Split('\n');
        var startLine = Math.Max(0, rawLines.Length - OutputMaxLines);
        var kept = new List<string>(rawLines.Length - startLine);
        for (var i = startLine; i < rawLines.Length; i++)
        {
            var line = rawLines[i];
            if (line.Contains('\r'))
            {
                var segs = line.Split('\r');
                line = "";
                for (var s = segs.Length - 1; s >= 0; s--)
                    if (segs[s].Length > 0) { line = segs[s]; break; }
            }
            if (line.Length > OutputMaxLineChars) line = "\u2026" + line[^OutputMaxLineChars..];
            kept.Add(line);
        }
        return string.Join("\n", kept);
    }

    static List<(string Id, OutputTailCache Cache)> ReadOutputTails(List<RunningWork> targets, Dictionary<string, OutputTailCache> snapshot)
    {
        var results = new List<(string, OutputTailCache)>();
        foreach (var item in targets)
        {
            var file = item.OutputPath!;
            snapshot.TryGetValue(item.Id, out var prev);
            if (!File.Exists(file))
            {
                var msg = prev is { Existed: true } ? "The output file is no longer there." : "No output yet.";
                if (prev is null || prev.Text != msg)
                    results.Add((item.Id, new OutputTailCache(file, -1, DateTime.MinValue, msg, prev?.Existed == true)));
                continue;
            }
            try
            {
                var info = new FileInfo(file);
                if (prev is { Existed: true } && prev.File == file && prev.Length == info.Length && prev.LastWriteUtc == info.LastWriteTimeUtc)
                    continue;
                using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
                var len = stream.Length;
                if (len == 0)
                {
                    results.Add((item.Id, new OutputTailCache(file, 0, info.LastWriteTimeUtc, "No output yet.", true)));
                    continue;
                }
                var startPos = Math.Max(0, len - OutputTailBytes);
                stream.Seek(startPos, SeekOrigin.Begin);
                var buf = new byte[(int)(len - startPos)];
                var read = 0;
                while (read < buf.Length)
                {
                    var n = stream.Read(buf, read, buf.Length - read);
                    if (n == 0) break;
                    read += n;
                }
                var tail = DecodeTailBytes(buf, read, startedInsideFile: startPos > 0);
                results.Add((item.Id, new OutputTailCache(file, info.Length, info.LastWriteTimeUtc, string.IsNullOrEmpty(tail) ? "No output yet." : tail, true)));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                const string msg = "The output cannot be read right now.";
                if (prev is null || prev.Text != msg)
                    results.Add((item.Id, new OutputTailCache(file, -1, DateTime.MinValue, msg, prev?.Existed == true)));
            }
        }
        return results;
    }

    static List<((string Id, string ConversationId) Key, ThreadActionCache? Cache)> ReadThreadTails(
        List<WorkingThread> targets,
        Dictionary<(string Id, string ConversationId), ThreadActionCache> snapshot,
        Func<string, bool, string?> locate)
    {
        var results = new List<((string, string), ThreadActionCache?)>();
        foreach (var item in targets)
        {
            var key = (item.Id, item.ConversationId);
            snapshot.TryGetValue(key, out var prev);
            try
            {
                var file = prev is not null && File.Exists(prev.File)
                    ? prev.File
                    : locate(item.ConversationId, item.Provider == "gemini");
                if (string.IsNullOrEmpty(file) || !File.Exists(file))
                {
                    if (prev is not null) results.Add((key, null));
                    continue;
                }
                var info = new FileInfo(file);
                if (prev is not null && prev.File == file && prev.Length == info.Length && prev.LastWriteUtc == info.LastWriteTimeUtc)
                    continue;
                using var stream = TranscriptHistory.Open(file);
                var end = TranscriptReader.LineStart(stream, stream.Length, ThreadTailMax);
                if (end < 0)
                {
                    if (prev is not null) results.Add((key, null));
                    continue;
                }
                var window = TranscriptWindow.LoadEnd(stream, Math.Max(0, end - ThreadTailBytes), end, whole: false, step: ThreadTailBytes, most: ThreadTailMax, quick: true);
                if (window is null)
                {
                    if (prev is not null) results.Add((key, null));
                    continue;
                }
                var built = ChatTurns.Build(window.Model.Items);
                var last = built.Count > 0 ? built[^1] : null;
                var action = WorkingThreads.CurrentAction(last);
                var since = At(last?.Ask?.Timestamp);
                results.Add((key, new ThreadActionCache(file, info.Length, info.LastWriteTimeUtc, action, since)));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                if (prev is not null) results.Add((key, null));
            }
        }
        return results;
    }
}
