using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The chat view of a thread: your messages on the right, each turn's work folded under "Worked for …" (the newest
/// turn's left open) with its answer open, steps as muted rows that open to the command and its output, and the message box.
/// It reads the transcript file the client writes; what you send is typed into the running session.
/// Beside this file: Turns (the rows), Markdown, Code, Links (what they show), Paging (long conversations and the timeline),
/// Cards (what stands above the box), Composer (the box), Side (the column at the right), Elements (the small parts).</summary>
sealed partial class ChatView : Border
{
    readonly ChatThread thread;
    /// <summary>The transcript to read instead of the thread's own (a test, a capture).</summary>
    internal string? Transcript { get; init; }
    /// <summary>What finds a conversation's transcript instead of <see cref="FileOfConversation"/> (a test).</summary>
    internal Func<string, string?>? Locate { get; init; }
    string? pathFor, path;
    TranscriptModel model = new();
    TranscriptTail tail = new();
    // Lazy loading: the view holds a window of the transcript, [start, offset). It starts with the last InitialTail bytes;
    // scrolling to the top loads Chunk more before it and scrolling to the bottom of a window that is not the end loads Chunk
    // more after it, off the UI thread, whole turns where the index knows them. A window over MaxWindow lets go of its far
    // end. While "attached" the window ends at the transcript's end and follows it as it grows; the timeline's jumps and
    // the far-end trimming detach it, and "Jump to latest" (or sending a message) brings it back.
    // A long turn that goes on is kept from its message on up to MaxTurn.
    const int InitialTail = 512 * 1024, Chunk = 1024 * 1024, MaxWindow = 4 * 1024 * 1024, MaxTurn = 4 * MaxWindow;
    long start = -1, offset, firstSize;
    /// <summary>Up to where the transcript is drawn (a test).</summary>
    internal long Drawn => offset;
    bool loadingEarlier, attached = true;
    // Counts the conversations shown: what was read for one is not for the next.
    int shown;
    // How the file was at the last look, and how long when a large gain was last loaded.
    TranscriptHistory.Stamp? stamp;
    long loadedAt;
    // The part shown, away from the end, is of a transcript that was written anew since: it is loaded again.
    bool outdated;
    // You are at the end, and stay there as it grows. Opening a row there ends it: the row must not run away from you.
    bool following = true;
    // The turns of the whole transcript (the timeline), built on first need, then kept up to date as the file grows.
    TranscriptIndex index = new();
    bool indexing, indexWanted;

    readonly StackPanel turnRows = new(), waitingRows = new();
    readonly RowList turnList, waitingList;
    readonly TextBlock note = Note("");
    readonly TextBlock workingLine = Text("");
    readonly StackPanel rows = new() { Margin = new Thickness(16, 8, 16, 12) };
    readonly ScrollViewer scroll = new() { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled };
    readonly Button earlier, later, latest;
    readonly Border timelineCard;
    readonly ListBox timelineList;
    readonly TextBox timelineFilter;
    readonly TextBlock timelineCount;
    readonly TextBlock titleText = Text("", "textBrush", "Text13");
    SignInButton? signInButton;
    readonly DispatcherTimer timer;
    List<ChatTurn> turns = [];
    bool working;
    // The last turn has not ended: it works, waits for you, or has only just been asked.
    bool going;

    public ChatView(ChatThread thread)
    {
        this.thread = thread;
        (turnList, waitingList, cardList) = (new RowList(turnRows), new RowList(waitingRows), new RowList(cards));
        Background = B("terminalBrush");
        var layout = new DockPanel();
        composer = BuildComposer();
        InitThreads();
        foreach (var bottom in new FrameworkElement[] { composer, workingThreads, cards })
        {
            DockPanel.SetDock(bottom, Dock.Bottom);
            layout.Children.Add(bottom);
        }
        var header = Header();
        DockPanel.SetDock(header, Dock.Top);
        layout.Children.Add(header);
        DockPanel.SetDock(progress, Dock.Top);
        layout.Children.Add(progress);
        progress.Click += (_, _) => OpenStage(progress);
        progress.SizeChanged += (_, _) => FitProgress();
        (earlier, later, latest) = BuildPaging();
        workingLine.Margin = new Thickness(0, 6, 0, 6);
        workingLine.Visibility = note.Visibility = Visibility.Collapsed;
        foreach (var part in new UIElement[] { earlier, note, turnRows, workingLine, waitingRows, later }) rows.Children.Add(part);
        scroll.Content = rows;
        (timelineCard, timelineList, timelineFilter, timelineCount) = BuildTimeline();
        BuildSide();
        AddToChat();
        TakeDrops();
        // The cards float over the conversation: it keeps its width and its scroll bar.
        var stage = new Grid { Children = { scroll, side, timelineCard, latest } };
        stage.SizeChanged += (_, e) => side.MaxHeight = timelineCard.MaxHeight = Math.Max(120, e.NewSize.Height - 20);
        layout.Children.Add(stage);
        Child = layout;
        timer = new DispatcherTimer(DispatcherPriority.Background, Dispatcher) { Interval = Idle };
        timer.Tick += (_, _) => Look();
        IsVisibleChanged += (_, _) =>
        {
            if (!IsVisible)
            {
                timer.Stop();
                return;
            }
            side.Visibility = sideOpen && !timelineOpen ? Visibility.Visible : Visibility.Collapsed;
            FindMissingFiles(true);
            Look();
            timer.Start();
        };
        FollowDraft();
        Follow();
        ShowDraft();
    }

    static readonly TimeSpan Idle = TimeSpan.FromSeconds(5), Busy = TimeSpan.FromSeconds(1);

    DockPanel Header()
    {
        titleText.FontWeight = FontWeights.SemiBold;
        var more = HeaderButton("\uE712", "More", "More");
        more.Click += (_, _) =>
        {
            var menu = ShellMenus.Build([new MenuSpec("normal", "Copy conversation", Action: "copy"), new MenuSpec("normal", "Copy session id", Action: "id")], _ => true, action =>
                ToClipboard(action == "id" ? thread.Conversation() : string.Join("\n\n", model.Items.Select(i => i switch
                {
                    UserMessageItem u => "You: " + (ClientCommand.Parse(u.UserText)?.Text ?? PastedText.Plain(u.UserText)),
                    AssistantTextItem a => a.Text,
                    _ => "",
                }).Where(t => t.Length > 0))));
            menu.PlacementTarget = more;
            menu.Placement = PlacementMode.Bottom;
            menu.IsOpen = true;
        };
        var toggle = HeaderButton("\uE8A0", "Side column", "Progress, scheduled tasks, changes, subagents and sources");
        toggle.Click += (_, _) => ToggleSide();
        var timeline = HeaderButton("\uE81C", "Timeline", "Timeline of your messages: jump to any point of the conversation");
        timeline.Click += (_, _) => ShowTimeline(!timelineOpen);
        var provider = thread.Provider() ?? "chatgpt";
        signInButton = new SignInButton(provider) { Margin = new Thickness(0, 0, 4, 0) };
        signInButton.Click += (_, _) => thread.SignInAct();
        SignInChanged();
        var header = new DockPanel { Margin = new Thickness(16, 6, 10, 2) };
        foreach (var button in new FrameworkElement[] { toggle, timeline, more, signInButton })
        {
            DockPanel.SetDock(button, Dock.Right);
            header.Children.Add(button);
        }
        header.Children.Add(titleText);
        return header;
    }

    public void SignInChanged()
    {
        if (signInButton is not null && thread.SignInState() is { } state) signInButton.Update(state);
    }

    /// <summary>A selection made with the mouse gets an "Add to chat" button: the text goes in the message box as a quote.</summary>
    void AddToChat()
    {
        var picked = "";
        Popup popup = null!;
        var add = Word("Add to chat", () =>
        {
            popup.IsOpen = false;
            Quote(picked);
        }, brush: "textBrush");
        popup = new Popup
        {
            StaysOpen = false, AllowsTransparency = true, PlacementTarget = rows, Placement = PlacementMode.Relative,
            Child = new Border { Background = B("surfaceBrush"), BorderBrush = B("borderBrush"), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(8), Padding = new Thickness(2), Child = add },
        };
        rows.AddHandler(MouseLeftButtonUpEvent, new MouseButtonEventHandler((_, e) =>
        {
            for (var at = e.OriginalSource as DependencyObject; at is not null; at = Above(at))
                if (at is RichTextBox { Selection.IsEmpty: false } box)
                {
                    picked = TextOf(box.Selection.Start, box.Selection.End);
                    if (picked.Trim().Length == 0) return;
                    var where = e.GetPosition(rows);
                    (popup.HorizontalOffset, popup.VerticalOffset) = (Math.Max(0, where.X - 40), Math.Max(0, where.Y - 38));
                    popup.IsOpen = true;
                    return;
                }
        }), true);
    }

    // ---------- the transcript ----------

    /// <summary>Goes on to the conversation the thread is in now. Of another one before it nothing stays: not its rows, not what is
    /// still being read of it, not its messages for Up, nor one recalled in the box, whether its file is still there or not. True when there was one.</summary>
    bool Follow()
    {
        var id = thread.Conversation();
        var another = Transcript is null && pathFor is not null && pathFor != id;
        if (another)
        {
            // Its file may not be there yet. It is read from its end.
            shown++;
            loadingEarlier = false;
            (path, stamp) = (null, null);
            indexWanted = timelineOpen;
            NewIndex();
            attached = following = true;
            outdated = false;
            (start, offset, firstSize, loadedAt) = (-1, 0, 0, 0);
            (model, tail, turns, sentBefore) = (new TranscriptModel(), new TranscriptTail(), [], []);
            turnList.Clear();
            open.Clear();
            NewList();
        }
        if (Transcript is null) pathFor = id;
        thread.Drafts.In(thread.Id, id);
        return another;
    }

    /// <summary>Before something is done with the conversation shown: it is the one the thread is in.</summary>
    void Here()
    {
        if (Follow()) Look();
    }

    string? Find()
    {
        if (Transcript is not null) return path = Transcript;
        if (path is not null && File.Exists(path)) return path;
        return path = string.IsNullOrEmpty(pathFor) ? null : (Locate ?? FileOfConversation)(pathFor);
    }

    string? FileOfConversation(string id) => FileOfConversation(id, thread.Gemini);

    internal static string? FileOfConversation(string id, bool gemini)
    {
        if (gemini) return Antigravity.TranscriptFile(id);
        try
        {
            var projects = Path.Combine(ClaudeRegistry.Home(), "projects");
            if (!Directory.Exists(projects)) return null;
            foreach (var dir in Directory.EnumerateDirectories(projects))
            {
                var candidate = Path.Combine(dir, id + ".jsonl");
                if (File.Exists(candidate)) return candidate;
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        return null;
    }

    /// <summary>The session's state changed: the view looks at once.</summary>
    public void StatusChanged()
    {
        if (IsVisible) Look();
    }

    /// <summary>Looks at the transcript and the session, and draws what changed.</summary>
    void Look()
    {
        Refresh(false);
        ShowProgress();
        RefreshSide();
        ShowNow();
    }

    /// <summary>Reads what the transcript gained. Nothing is drawn when it gained nothing.</summary>
    internal void Refresh(bool toEnd)
    {
        Follow();
        if (loadingEarlier) return;
        using var doing = UiWatchdog.Enter("the chat view's transcript");
        if (Find() is not { } file)
        {
            turns = [];
            turnList.Clear();
            Notice("No transcript yet.");
            return;
        }
        if (WrittenAnew(file))
        {
            NewIndex();
            NewList();
            // The part shown at the end looks for itself whether it changed (its tail); another one is loaded again.
            tail.Distrust();
            loadedAt = 0;
            outdated = !attached;
        }
        if (outdated && !attached)
        {
            if (start < LengthOf(file)) _ = LoadWindow(start, offset, Placement.Keep);
            else (attached, start) = (true, -1);
        }
        UpdateIndex(file);
        // A window away from the end stays as it is; the timeline, the checklist and "Jump to latest" still see what is added.
        if (attached) Gain(file, toEnd);
        WatchList(file);
    }

    /// <summary>Whether the transcript is no longer the one of the last look gone on.</summary>
    bool WrittenAnew(string file)
    {
        try
        {
            var (before, now) = (stamp, TranscriptHistory.StampOf(file));
            stamp = now;
            return before is { } was && !now.Continues(was);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return false; }
    }

    /// <summary>A long live session: while you are at the end, the window starts again from the last part instead of growing on.</summary>
    bool TooLong => following && offset - start > Math.Max(MaxWindow, 2 * firstSize);

    void Gain(string file, bool toEnd)
    {
        try
        {
            if (start >= 0)
            {
                var read = tail.Read(file);
                if (read.WasReset)
                {
                    start = -1;
                    NewIndex();
                    NewList();
                }
                else if (tail.Behind > 0)
                {
                    // A lot at once: it is loaded beside the window's work, once for each length (its last line may not be whole yet),
                    // with what is shown before it: a result belongs to a call there.
                    if (loadedAt == tail.Behind) return;
                    loadedAt = tail.Behind;
                    _ = TooLong ? LoadWindow(offset - InitialTail, long.MaxValue, Placement.Trim) : LoadWindow(start, long.MaxValue, Placement.Grow);
                    return;
                }
                else if (read.Lines.Count == 0 && !toEnd) return;
                else
                {
                    offset = read.NewOffset;
                    model.Append(read.Lines);
                    if (TooLong) _ = LoadWindow(offset - InitialTail, long.MaxValue, Placement.Trim);
                }
            }
            if (start < 0 && !ReadEnd(file)) return;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return; }
        Render(toEnd);
        Confirm();
    }

    /// <summary>The first read: only the end of the transcript, in whole lines. A line can be long (a message with a picture):
    /// false when so much has to be read that it is done beside the window's work, and drawn then, also when the calls of the
    /// results at the end are further back.</summary>
    bool ReadEnd(string file)
    {
        using var stream = TranscriptHistory.Open(file);
        var end = TranscriptReader.LineStart(stream, stream.Length, Chunk);
        if (end < 0 || TranscriptWindow.LoadEnd(stream, end - InitialTail, end, whole: false, step: 64 * 1024, most: Chunk, quick: true) is not { } window)
        {
            Notice("Reading the conversation…");
            _ = LoadWindow((end < 0 ? stream.Length : end) - InitialTail, long.MaxValue, Placement.End);
            return false;
        }
        var follow = new TranscriptTail();
        follow.Start(stream, window.First, window.End);
        (model, start, offset, firstSize, tail) = (window.Model, window.First, window.End, window.End - window.First, follow);
        return true;
    }

    // ---------- what is drawn ----------

    void Notice(string? text)
    {
        note.Text = text ?? "";
        note.Visibility = text is null ? Visibility.Collapsed : Visibility.Visible;
    }

    void Render(bool toEnd)
    {
        if (toEnd) following = true;
        earlier.Visibility = start > 0 ? Visibility.Visible : Visibility.Collapsed;
        later.Visibility = attached ? Visibility.Collapsed : Visibility.Visible;
        turns = ChatTurns.Build(model.Items);
        Notice(turns.Count > 0 ? null : start > 0 ? "Nothing to show in this part. The messages are before it." : "The transcript is empty.");
        (working, going) = Working();
        DrawTurns();
        DrawCards();
        if (following && attached) scroll.ScrollToEnd();
        ShowLatest();
    }

    /// <summary>What changes without the transcript: the session's state, the time it has worked, the model.</summary>
    void ShowNow()
    {
        var was = going;
        (working, going) = Working();
        if (was != going) DrawTurns();
        timer.Interval = working ? Busy : Idle;
        stopButton.Visibility = working ? Visibility.Visible : Visibility.Collapsed;
        sendButton.Visibility = working ? Visibility.Collapsed : Visibility.Visible;
        ShowWorking();
        ShowThreads();
        SetText(titleText, thread.Title());
        ShowChips();
        ShowWidth();
        DrawCards();
    }

    static void SetText(TextBlock block, string text)
    {
        if (block.Text != text) block.Text = text;
    }

    /// <summary>Whether the model works: the session says so. Without a status: while the last thing in the transcript is
    /// your message, a thought or a call still waiting for its result, and the file changed in the last ten minutes. A session
    /// that waits for you does not work, and its turn goes on.</summary>
    (bool Working, bool Going) Working()
    {
        if (!attached) return (false, false);
        if (thread.Status() == "waiting") return (false, true);
        var works = Works();
        return (works, works || JustAsked());
    }

    /// <summary>Your message is in the transcript a moment before the session says that it works.</summary>
    bool JustAsked() => turns.Count > 0 && turns[^1] is { Steps.Count: 0, Answer.Count: 0, Interrupted: false, Ask: { } ask }
        && At(ask.Timestamp) is { } at && (DateTimeOffset.Now - at).Duration() < TimeSpan.FromSeconds(10);

    bool Works()
    {
        switch (thread.Status())
        {
            case "busy": return true;
            case "idle" or "scheduled" or "background" or "ended" or "error" or "starting" or "detached": return false;
        }
        if (turns.Count == 0 || turns[^1].Interrupted || path is null) return false;
        var turn = turns[^1];
        var open = turn.Steps.Count == 0 && turn.Answer.Count == 0 || turn.Steps.Count > 0 && turn.Steps[^1] is ThinkingItem || turn.Calls.Any(c => c.IsPending);
        try { return open && DateTime.UtcNow - File.GetLastWriteTimeUtc(path) < TimeSpan.FromMinutes(10); }
        catch (IOException) { return false; }
    }

    /// <summary>"Working · 1m 05s · Ran npm test": one line whose text changes.</summary>
    void ShowWorking()
    {
        workingLine.Visibility = working ? Visibility.Visible : Visibility.Collapsed;
        if (!working) return;
        var turn = turns.Count > 0 ? turns[^1] : null;
        var time = At(turn?.Ask?.Timestamp) is { } since && DateTimeOffset.Now - since is { Ticks: > 0 } took ? Span(took) : null;
        var step = WorkingThreads.CurrentAction(turn);
        SetText(workingLine, string.Join(" · ", new[] { "Working", time, step }.OfType<string>()));
    }

    static DateTimeOffset? At(string? timestamp) =>
        DateTimeOffset.TryParse(timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var at) ? at : null;

    internal static string Span(TimeSpan time) =>
        time.TotalHours >= 1 ? $"{(int)time.TotalHours}h {time.Minutes:00}m" : time.TotalMinutes >= 1 ? $"{time.Minutes}m {time.Seconds:00}s" : $"{Math.Max(1, (int)time.TotalSeconds)}s";

    /// <summary>The conversation, the cards and the box share one width, as the setting says.</summary>
    void ShowWidth()
    {
        var width = thread.Width().Pixels();
        if (rows.MaxWidth == width) return;
        rows.MaxWidth = width;
        cards.MaxWidth = workingThreads.MaxWidth = composer.MaxWidth = width;
    }
}
