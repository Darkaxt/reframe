using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

[Collection("theme")]
public class WorkingThreadsTests
{
    static SessionRecord Record(string id, string name, string? openedBy = null, string? sidebarParent = null,
        string provider = "anthropic", double lastActive = 100, double? pausedAt = null) => new()
    {
        Id = id,
        Name = name,
        OpenedBy = openedBy,
        SidebarParent = sidebarParent,
        LastActiveAt = lastActive,
        PausedAt = pausedAt,
        ClaudeSessionId = "conv-" + id,
        Launch = new LaunchOptions { Provider = provider },
    };

    [Fact]
    public void Select_follows_sidebar_tree_orders_waiting_first_and_excludes_inactive_or_paused()
    {
        var sessions = new Dictionary<string, SessionRecord>
        {
            ["mgr"] = Record("mgr", "Manager", lastActive: 500),
            ["w1"] = Record("w1", "Worker 1", openedBy: "mgr", lastActive: 400, provider: "anthropic"),
            ["w2"] = Record("w2", "Auditor", openedBy: "mgr", lastActive: 300, provider: "chatgpt"),
            ["g1"] = Record("g1", "Search", openedBy: "w2", lastActive: 350, provider: "gemini"),
            ["dragged"] = Record("dragged", "Dragged In", openedBy: "other", sidebarParent: "mgr", lastActive: 450),
            ["detached"] = Record("detached", "Moved Out", openedBy: "mgr", sidebarParent: "", lastActive: 460),
            ["paused"] = Record("paused", "Paused", openedBy: "mgr", lastActive: 470, pausedAt: 12345),
            ["ready"] = Record("ready", "Ready", openedBy: "mgr", lastActive: 480),
            ["ended"] = Record("ended", "Ended", openedBy: "mgr", lastActive: 490),
            ["bg"] = Record("bg", "Builder", openedBy: "mgr", lastActive: 200),
            ["other"] = Record("other", "Other", lastActive: 100),
        };
        var statuses = new Dictionary<string, string>
        {
            ["mgr"] = "idle",
            ["w1"] = "busy",
            ["w2"] = "starting",
            ["g1"] = "waiting",
            ["dragged"] = "busy",
            ["detached"] = "busy",
            ["paused"] = "busy",
            ["ready"] = "idle",
            ["ended"] = "ended",
            ["bg"] = "background",
            ["other"] = "busy",
        };
        var bgSince = DateTime.UtcNow.AddMinutes(-3);
        var list = WorkingThreads.Select("mgr", sessions, id => statuses[id], id => id == "bg" ? ("cargo build", bgSince) : null);

        Assert.Equal(["g1", "dragged", "w1", "w2", "bg"], list.Select(t => t.Id));
        Assert.Equal("Auditor \u203A Search", WorkingThreads.DisplayName(list[0]));
        Assert.Equal("Dragged In", WorkingThreads.DisplayName(list[1]));
        Assert.Equal("cargo build", list[4].BackgroundLabel);
        Assert.Equal("5 threads at work, 1 needs you", WorkingThreads.Summary(list));
    }

    [Fact]
    public void Select_handles_cycles_and_twenty_threads_truncate_to_four()
    {
        var sessions = new Dictionary<string, SessionRecord>
        {
            ["mgr"] = Record("mgr", "Manager", sidebarParent: "c1"),
            ["c1"] = Record("c1", "Cycle", sidebarParent: "mgr", lastActive: 1000),
        };
        for (var i = 1; i <= 20; i++)
            sessions[$"t{i}"] = Record($"t{i}", $"Worker {i}", openedBy: "mgr", lastActive: i);

        var list = WorkingThreads.Select("mgr", sessions, _ => "busy");
        Assert.Equal(20, list.Count);
        var (shown, hidden) = WorkingThreads.Visible(list, showAll: false);
        Assert.Equal(4, shown.Count);
        Assert.Equal(16, hidden);
        Assert.Equal("Worker 20", shown[0].Name);
    }

    [Fact]
    public void CurrentAction_matches_pending_call_and_thinking()
    {
        using var callFile = new SyntheticTranscript().You("u1", "Run").Runs("1", "npm test", "Runs npm test");
        var callModel = new TranscriptModel();
        callModel.Append(new TranscriptTail().Read(callFile.File).Lines);
        Assert.Equal("Running npm test", WorkingThreads.CurrentAction(ChatTurns.Build(callModel.Items).LastOrDefault()));

        using var thinkFile = new SyntheticTranscript().You("u1", "Think").Thinks("t1", "Planning.");
        var thinkModel = new TranscriptModel();
        thinkModel.Append(new TranscriptTail().Read(thinkFile.File).Lines);
        Assert.Equal("Thinking", WorkingThreads.CurrentAction(ChatTurns.Build(thinkModel.Items).LastOrDefault()));

        Assert.Null(WorkingThreads.CurrentAction(null));
    }

    [Fact]
    public void ChatView_shows_jumps_preserves_draft_folds_and_clears_when_last_ends()
    {
        using var childFile = new SyntheticTranscript()
            .You("u1", "Run tests").Runs("1", "dotnet test", "Runs tests");
        using var mgrFile = new SyntheticTranscript().You("u1", "Start workers").Says("a1", "Started.");

        WpfThread.Run(() =>
        {
            var items = new List<WorkingThread>
            {
                new("w1", "Worker 1", null, "waiting", "anthropic", 200, "conv-w1"),
                new("w2", "Search", "Auditor", "busy", "gemini", 100, "conv-w2"),
            };
            var folded = false;
            string? jumped = null;
            var drafts = WpfThread.Drafts();
            drafts.Edit("mgr", "keep this draft", 15);
            var thread = new ChatThread
            {
                Id = "mgr",
                Drafts = drafts,
                Conversation = () => "conv-mgr",
                Title = () => "Manager",
                Provider = () => "anthropic",
                Status = () => "idle",
                WorkingThreads = () => items,
                ShowThread = id => jumped = id,
                ThreadsFolded = () => folded,
                SetThreadsFolded = f => folded = f,
            };
            var (view, window) = WpfThread.Chat(mgrFile.File, width: 900, height: 800, thread: thread);
            using (window)
            {
                // Click first row -> jumps and keeps draft.
                view.ThreadsChanged();
                view.UpdateLayout();
                var rowBtn = WpfThread.All<Button>(view).FirstOrDefault(b => AutomationProperties.GetName(b).StartsWith("Worker 1, Needs you, Claude", StringComparison.Ordinal));
                Assert.NotNull(rowBtn);
                rowBtn!.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                Assert.Equal("w1", jumped);
                Assert.Equal("keep this draft", drafts.Of("mgr").Text);

                // Fold persists through SetThreadsFolded.
                var foldBtn = WpfThread.All<Button>(view).FirstOrDefault(b => AutomationProperties.GetName(b).Contains("2 threads at work, 1 needs you", StringComparison.Ordinal));
                Assert.NotNull(foldBtn);
                foldBtn!.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                Assert.True(folded);
                view.UpdateLayout();
                Assert.DoesNotContain(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).StartsWith("Worker 1, Needs you", StringComparison.Ordinal));

                // When last thread ends, the strip disappears at once.
                items.Clear();
                view.ThreadsChanged();
                view.UpdateLayout();
                Assert.DoesNotContain(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).Contains("thread at work", StringComparison.Ordinal));
            }
        });
    }

    [Fact]
    public void ChatView_does_not_read_child_transcript_when_hidden_and_reads_tail_when_visible()
    {
        using var childFile = new SyntheticTranscript()
            .You("u1", "Run build").Runs("1", "npm test", "Runs npm test");
        using var mgrFile = new SyntheticTranscript().You("u1", "Go").Says("a1", "Working.");

        WpfThread.Run(() =>
        {
            var items = new List<WorkingThread> { new("w1", "Worker", null, "busy", "anthropic", 100, "conv-w1") };
            var thread = new ChatThread
            {
                Id = "mgr",
                Drafts = WpfThread.Drafts(),
                Conversation = () => "conv-mgr",
                WorkingThreads = () => items,
            };
            var view = new ChatView(thread) { Transcript = mgrFile.File, LocateThread = (_, _) => childFile.File, Visibility = Visibility.Collapsed };
            // While collapsed (terminal shown), nothing is read.
            view.ThreadsChanged();
            Assert.Equal(0, view.ThreadReadCount);

            // Once shown in a window, tail is read off the UI thread.
            var window = new Window { Width = 900, Height = 700, ShowInTaskbar = false, ShowActivated = false, Content = view };
            window.Show();
            try
            {
                view.Visibility = Visibility.Visible;
                view.ThreadsChanged();
                WpfThread.Until(() => view.ThreadReadCount > 0);
                view.UpdateLayout();
                Assert.Contains(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).Contains("Running npm test", StringComparison.Ordinal));
            }
            finally { window.Close(); }
        });
    }

    [Fact]
    public void Summary_and_VisibleCombined_include_threads_shells_and_monitors()
    {
        var threads = new List<WorkingThread>
        {
            new("t1", "Auditor", null, "waiting", "anthropic", 200, "c1"),
            new("t2", "Builder", null, "busy", "chatgpt", 100, "c2"),
        };
        var running = new List<RunningWork>
        {
            new("r1", RunningKind.Shell, "dotnet test", "dotnet test --filter Foo", DateTimeOffset.UtcNow.AddMinutes(-2), null, null),
            new("r2", RunningKind.Monitor, "Watch CI", "gh run watch", DateTimeOffset.UtcNow.AddMinutes(-1), DateTimeOffset.UtcNow.AddMinutes(5), null),
            new("r3", RunningKind.Agent, "Helper", "Check logs", DateTimeOffset.UtcNow.AddSeconds(-30), null, null),
        };
        Assert.Equal("2 threads at work, 1 needs you, 1 shell, 1 monitor, 1 agent", WorkingThreads.Summary(threads, running));
        var (shownT, shownR, hidden) = WorkingThreads.VisibleCombined(threads, running, showAll: false);
        Assert.Single(shownT);
        Assert.Equal("waiting", shownT[0].Status);
        Assert.Equal(3, shownR.Count);
        Assert.Equal(1, hidden);
        Assert.Equal("1 thread more", WorkingThreads.HiddenSummary(threads.Skip(shownT.Count).ToList(), running.Skip(shownR.Count).ToList()));
        Assert.Equal("1 shell", WorkingThreads.Summary([], [running[0]]));

        // #934: Four questions fill all four lines; own running work does not displace a question.
        var fourQuestions = Enumerable.Range(1, 4).Select(i => new WorkingThread($"q{i}", $"Q{i}", null, "waiting", "anthropic", 500 - i, $"c{i}")).ToList();
        var (qt, qr, qh) = WorkingThreads.VisibleCombined(fourQuestions, running.Take(2).ToList(), showAll: false);
        Assert.Equal(4, qt.Count);
        Assert.Empty(qr);
        Assert.Equal(2, qh);

        // With 1 question, 4 busy threads and 2 running items: question (1), running (2), other thread (1).
        var fiveThreads = Enumerable.Range(1, 5).Select(i => new WorkingThread($"t{i}", $"T{i}", null, i == 1 ? "waiting" : "busy", "anthropic", 500 - i, $"c{i}")).ToList();
        var twoRunning = running.Take(2).ToList();
        var (st, sr, h) = WorkingThreads.VisibleCombined(fiveThreads, twoRunning, showAll: false);
        Assert.Equal(2, st.Count);
        Assert.Equal(2, sr.Count);
        Assert.Equal(3, h);
        Assert.Equal("3 threads more", WorkingThreads.HiddenSummary(fiveThreads.Skip(2).ToList(), twoRunning.Skip(2).ToList()));
    }

    [Fact]
    public void Select_preserves_nested_sidebar_order_and_unnamed_labels()
    {
        var sibling = Record("sibling", "", openedBy: "mgr", lastActive: 200);
        sibling.Cwd = @"C:\Projects\Demo";
        var sessions = new Dictionary<string, SessionRecord>
        {
            ["mgr"] = Record("mgr", "Manager"),
            ["parent"] = Record("parent", "Parent", openedBy: "mgr", lastActive: 100),
            ["grand"] = Record("grand", "Grand", openedBy: "parent", lastActive: 900),
            ["sibling"] = sibling,
        };
        var list = WorkingThreads.Select("mgr", sessions, _ => "busy");
        // Sibling (200) comes before Parent (100), and Parent comes before its own child Grand (900).
        Assert.Equal(["sibling", "parent", "grand"], list.Select(t => t.Id));
        Assert.Equal("Demo", list[0].Name);
    }

    [Fact]
    public void FindStartingCall_prefers_exact_id_then_output_path_then_newest_command_at_or_before_since()
    {
        using var file = new SyntheticTranscript()
            .You("u1", "First run").Runs("c1", "npm test", "First").Ends("c1", "log: /tmp/a.log")
            .You("u2", "Second run").Runs("c2", "npm test", "Second").Ends("c2", "log: /tmp/b.log");
        var model = new TranscriptModel();
        model.Append(new TranscriptTail().Read(file.File).Lines);
        var turns = ChatTurns.Build(model.Items);

        // Exact id wins even if command matches earlier.
        var byId = ChatView.FindStartingCall(turns, new RunningWork("c2", RunningKind.Shell, "x", "npm test", DateTimeOffset.UtcNow, null, null));
        Assert.Equal("c2", byId?.Id);

        // Output path wins over earlier command.
        var byPath = ChatView.FindStartingCall(turns, new RunningWork("other", RunningKind.Shell, "x", "npm test", DateTimeOffset.UtcNow, null, "/tmp/b.log"));
        Assert.Equal("c2", byPath?.Id);

        // Same command twice: picks newest at or before Since.
        var byCmd = ChatView.FindStartingCall(turns, new RunningWork("other", RunningKind.Shell, "x", "npm test", DateTimeOffset.UtcNow.AddDays(1), null, null));
        Assert.Equal("c2", byCmd?.Id);

        // Monitor (no output path) and quoted command: task id found as whole word in first matching result.
        using var bgFile = new SyntheticTranscript()
            .You("u1", "Watch").Runs("m1", "gh run watch", "Monitor").Ends("m1", "Monitor started (task mon-42)")
            .Runs("m2", "echo check", "Check").Ends("m2", "Checking mon-42 status")
            .Runs("q1", "echo \"hello world\"", "Quoted").Ends("q1", "Command running in background with ID: bg-99");
        var bgModel = new TranscriptModel();
        bgModel.Append(new TranscriptTail().Read(bgFile.File).Lines);
        var bgTurns = ChatTurns.Build(bgModel.Items);
        Assert.Equal("m1", ChatView.FindStartingCall(bgTurns, new RunningWork("mon-42", RunningKind.Monitor, "Watch", null, DateTimeOffset.UtcNow, null, null))?.Id);
        Assert.Equal("q1", ChatView.FindStartingCall(bgTurns, new RunningWork("bg-99", RunningKind.Shell, "Quoted", "echo \"hello world\"", DateTimeOffset.UtcNow, null, null))?.Id);
    }

    [Fact]
    public void DecodeTailBytes_drops_partial_first_line_and_handles_long_lines_progress_bars_and_split_utf8()
    {
        var bytes = System.Text.Encoding.UTF8.GetBytes("héllo\nsecond line\nthird line\n");
        // Slice starting in the middle of 'é' (second byte of 2-byte UTF-8 sequence) with newlines.
        var slice = bytes[2..];
        Assert.Equal("second line\nthird line", ChatView.DecodeTailBytes(slice, slice.Length, startedInsideFile: true));

        // Without any newline, starting inside a UTF-8 character: skips continuation bytes and shows end of text.
        var noNl = System.Text.Encoding.UTF8.GetBytes("é" + new string('a', 3000) + "END");
        var splitNoNl = noNl[1..];
        var longDecoded = ChatView.DecodeTailBytes(splitNoNl, splitNoNl.Length, startedInsideFile: true);
        Assert.StartsWith("\u2026", longDecoded);
        Assert.EndsWith("END", longDecoded);
        Assert.DoesNotContain('\uFFFD', longDecoded);

        // Progress bar with \r (and trailing \r) keeps the last non-empty segment; \r\n stays a line end.
        var bar = System.Text.Encoding.UTF8.GetBytes("start\r\n10%\r50%\r100%\r");
        Assert.Equal("start\n100%", ChatView.DecodeTailBytes(bar, bar.Length, startedInsideFile: false));
    }

    [Fact]
    public void ChatView_keeps_button_instance_and_focus_across_ticks_and_handles_ended_thread_click()
    {
        using var mgrFile = new SyntheticTranscript().You("u1", "Go").Says("a1", "Running.");
        WpfThread.Run(() =>
        {
            var items = new List<WorkingThread>
            {
                new("w1", "Worker 1", null, "background", "anthropic", 200, "conv-w1", "cargo build", DateTime.UtcNow.AddSeconds(-10)),
            };
            var running = new List<RunningWork>
            {
                new("r1", RunningKind.Shell, "No-file shell", "echo hi", DateTimeOffset.UtcNow.AddSeconds(-5), null, null),
            };
            var shown = new List<string>();
            var thread = new ChatThread
            {
                Id = "mgr",
                Drafts = WpfThread.Drafts(),
                Conversation = () => "conv-mgr",
                Status = () => "idle",
                WorkingThreads = () => items,
                RunningWork = () => running,
                ShowThread = id =>
                {
                    if (items.Any(t => t.Id == id)) shown.Add(id);
                },
            };
            var (view, window) = WpfThread.Chat(mgrFile.File, width: 900, height: 800, thread: thread);
            using (window)
            {
                view.ThreadsChanged();
                view.UpdateLayout();
                var btn1 = WpfThread.All<Button>(view).First(b => AutomationProperties.GetName(b).StartsWith("Worker 1,", StringComparison.Ordinal));
                btn1.Focus();

                // Tick updates in place: exact same Button instance kept.
                view.ThreadsChanged();
                view.UpdateLayout();
                var btn2 = WpfThread.All<Button>(view).First(b => AutomationProperties.GetName(b).StartsWith("Worker 1,", StringComparison.Ordinal));
                Assert.Same(btn1, btn2);

                // Opening a running item with null OutputPath says its output is not kept in a file.
                var shellBtn = WpfThread.All<Button>(view).First(b => AutomationProperties.GetName(b).StartsWith("Shell, No-file shell", StringComparison.Ordinal));
                shellBtn.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                view.UpdateLayout();
                Assert.Contains(WpfThread.All<TextBlock>(view), t => t.Text == "Its output is not kept in a file.");

                // Thread ends between drawing and click: no exception, nothing opened wrongly, and row goes on ThreadsChanged.
                items.Clear();
                btn2.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                Assert.Empty(shown);
                view.ThreadsChanged();
                view.UpdateLayout();
                Assert.DoesNotContain(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).StartsWith("Worker 1,", StringComparison.Ordinal));
            }
        });
    }

    [Fact]
    public void ChatView_opens_running_shell_in_place_reads_output_and_shows_when_thread_is_idle()
    {
        using var mgrFile = new SyntheticTranscript().You("u1", "Start server").Runs("call-1", "npm start", "Starts server").Ends("call-1", "started");
        var outFile = Path.Combine(Path.GetTempPath(), $"reframe-running-{Guid.NewGuid():N}.log");
        File.WriteAllText(outFile, "line 1\nServer listening on 3000\n");
        try
        {
            WpfThread.Run(() =>
            {
                var running = new List<RunningWork>
                {
                    new("call-1", RunningKind.Shell, "Dev server", "npm start --port 3000", DateTimeOffset.UtcNow.AddMinutes(-1), null, outFile),
                };
                var thread = new ChatThread
                {
                    Id = "mgr",
                    Drafts = WpfThread.Drafts(),
                    Conversation = () => "conv-mgr",
                    Status = () => "idle",
                    RunningWork = () => running,
                };
                var (view, window) = WpfThread.Chat(mgrFile.File, width: 900, height: 800, thread: thread);
                using (window)
                {
                    view.ThreadsChanged();
                    view.UpdateLayout();
                    var rowBtn = WpfThread.All<Button>(view).FirstOrDefault(b => AutomationProperties.GetName(b).StartsWith("Shell, Dev server", StringComparison.Ordinal));
                    Assert.NotNull(rowBtn);
                    rowBtn!.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                    WpfThread.Until(() => WpfThread.All<TextBlock>(view).Any(t => t.Text.Contains("Server listening on 3000", StringComparison.Ordinal)));
                    Assert.Contains(WpfThread.All<TextBlock>(view), t => t.Text.Contains("npm start --port 3000", StringComparison.Ordinal));
                    Assert.Contains(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).Contains("Show where Dev server started", StringComparison.Ordinal));
                }
            });
        }
        finally { if (File.Exists(outFile)) File.Delete(outFile); }
    }
}
