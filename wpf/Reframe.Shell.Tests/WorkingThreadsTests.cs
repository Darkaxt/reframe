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
        Assert.Equal(2, shownT.Count);
        Assert.Equal(2, shownR.Count);
        Assert.Equal(1, hidden);
        Assert.Equal("1 shell", WorkingThreads.Summary([], [running[0]]));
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
