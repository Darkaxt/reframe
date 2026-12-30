using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Pictures of the chat view for people to look at: with REFRAME_PICTURES set to a folder (CI does), at the widths of a
/// window with one, two and four tiles.</summary>
[Collection("theme")]
public class ChatPicturesTests
{
    const string Answer = """
        ## What changed

        The parser now reads **nested lists**, *emphasis* and ~~struck~~ text, as [the guide](https://example.com) asks. See `src/Parser.cs:42`.

        1. The file is read in one pass
           - a list inside it keeps its place
           - and its marks
        2. The old reader is gone

        - [x] parser
        - [ ] pictures

        > [!NOTE]
        > A quote with a **title** of its own.

        ```csharp title="Parser.cs"
        /// The number of blocks, a comment long enough that it has to wrap somewhere in a tile that shares its window with three others
        public int Count(string text) => text.Split('\n').Count(line => line.Length > 0);
        ```

        | Case | Before | After |
        | :--- | ---: | :---: |
        | one row | 1,240 ms | 9 ms |
        | `a group` | not measured | 11 ms |

        ```bash
        dotnet test --filter Name~Parser
        ```
        """;

    static SyntheticTranscript Transcript() => new SyntheticTranscript()
        .You("u1", "Can the reader show lists properly?").Thinks("t1", "The reader splits on lines.").Says("a1", "I read the parser first.")
        .Runs("1", "rg -n List src", "Finds the list code").Ends("1", "src/Parser.cs:42: List").Calls("2", "Edit", new { file_path = "C:/work/src/Parser.cs", old_string = "a\nb", new_string = "a\nc\nd" }).Ends("2", "ok")
        .Says("a2", Answer)
        .You("u2", "Thanks. Now run every test, and tell me what fails.\n\nThe ones about the reader matter most.").Says("a3", "All of them, then.")
        .Runs("3", "dotnet test", "Runs all tests").Ends("3", "Exit code 1\n2 failed, 811 passed", error: true).Runs("4", "dotnet test --filter Reader", "Runs the reader's tests");

    [Theory]
    [InlineData("one-tile", 1600, 1000, "comfortable")]
    [InlineData("one-tile-wide", 1600, 1000, "wide")]
    // A column of 736 and of 860, beside the box's margins.
    [InlineData("cards", 907, 1000, "comfortable")]
    [InlineData("opened", 907, 1200, "comfortable")]
    [InlineData("threads", 907, 1000, "comfortable")]
    [InlineData("threads-narrow", 390, 900, "comfortable")]
    [InlineData("threads-and-running", 907, 1000, "comfortable")]
    [InlineData("idle-shell", 907, 1000, "comfortable")]
    public void It_can_be_drawn(string name, int width, int height, string column)
    {
        using var file = Transcript();
        using var claudeChild = new SyntheticTranscript()
            .You("u1", "Verify parser").Runs("c1", "dotnet test Reframe.Shell.sln --filter FullyQualifiedName~ParserTests", "Runs parser tests");
        using var geminiChild = new SyntheticTranscript()
            .You("u1", "Review diff").Runs("g1", "git diff --stat origin/main", "Checks diff");
        WpfThread.Run(() =>
        {
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader",
                Status = () => name == "cards" ? "waiting" : name == "idle-shell" ? "idle" : "busy", Model = () => new("Opus 5.6 · medium"), Width = () => ChatWidths.Parse(column),
                WorkingThreads = () => name is "threads" or "threads-narrow" ?
                [
                    new WorkingThread("w1", "Search", "Auditor", "waiting", "anthropic", 500, "c1"),
                    new WorkingThread("w2", "Parser", null, "busy", "chatgpt", 400, "c2"),
                    new WorkingThread("w3", "Builder", null, "background", "anthropic", 300, "c3", "dotnet test", DateTime.UtcNow.AddMinutes(-2)),
                    new WorkingThread("w4", "Reviewer", null, "starting", "gemini", 200, "c4"),
                    new WorkingThread("w5", "Docs", null, "busy", "anthropic", 100, "c5"),
                ] : name == "threads-and-running" ?
                [
                    new WorkingThread("w1", "Search", "Auditor", "waiting", "anthropic", 500, "c1"),
                    new WorkingThread("w2", "Parser", null, "busy", "chatgpt", 400, "c2"),
                ] : [],
                RunningWork = () => name == "threads-and-running" ?
                [
                    new RunningWork("r1", RunningKind.Shell, "Run test suite", "dotnet test Reframe.Shell.sln", DateTimeOffset.UtcNow.AddMinutes(-3), null, null),
                    new RunningWork("r2", RunningKind.Monitor, "Watch CI build", "gh run watch", DateTimeOffset.UtcNow.AddMinutes(-1), DateTimeOffset.UtcNow.AddMinutes(9), null),
                ] : name == "idle-shell" ?
                [
                    new RunningWork("r1", RunningKind.Shell, "Dev server", "npm run dev", DateTimeOffset.UtcNow.AddMinutes(-4), null, null),
                ] : [],
            };
            if (name == "cards")
            {
                thread.Drafts.End("thread", thread.Drafts.Begin("thread", "conversation", "And the slow ones?").Id, SendOutcome.Uncertain);
                thread.Drafts.End("thread", thread.Drafts.Begin("thread", "conversation", "Stop after the first.").Id, SendOutcome.NotWritten, "The session is not running.");
                thread.Drafts.Edit("thread", "A message not sent yet", 5);
            }
            var (view, window) = WpfThread.Chat(file.File, width: width, height: height, thread: thread);
            if (name is "threads" or "threads-narrow" or "threads-and-running")
                view.LocateThread = (convId, _) => convId switch { "c1" => claudeChild.File, "c2" => geminiChild.File, _ => null };
            using (window)
            {
                view.StatusChanged();
                if (name is "threads" or "threads-narrow" or "threads-and-running")
                    WpfThread.Until(() => view.ThreadReadCount >= 2);
                if (name == "opened")
                    foreach (var row in new[] { "Worked for ", "Thought ", "Ran rg", "Edited C:", "Ran 2 commands", "Ran dotnet test" })
                    {
                        view.UpdateLayout();
                        var button = WpfThread.All<Button>(view).FirstOrDefault(b => AutomationProperties.GetName(b).StartsWith(row, StringComparison.Ordinal));
                        button?.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                    }
                // The colours of the code come a moment later.
                var pause = DateTime.UtcNow.AddMilliseconds(600);
                WpfThread.Until(() => DateTime.UtcNow > pause);
                view.UpdateLayout();
                Assert.Equal(width, view.ActualWidth);
                Save(view, name, width, height);
            }
        });
    }

    /// <summary>The stage's line under the title, and the column: each task and file does something at a click.</summary>
    [Fact]
    public void The_column_shows_progress_and_its_rows_work()
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var done = new List<string>();
            var stage = new ThreadStage(42, "Folder ledger on the Disk page", "https://github.com/Acme/Alpha/issues/42", StagePhase.Active,
                [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], "Measure the added folders through the index", null, null, null, DateTimeOffset.UtcNow);
            ThreadStage? now = stage;
            static ScheduledTask Of(string id, string name, string status = "ACTIVE", string watch = "") => ScheduledTasks.FromFields(new Dictionary<string, object>
            {
                ["id"] = id, ["name"] = name, ["prompt"] = "Look.", ["status"] = status, ["rrule"] = "FREQ=DAILY", ["watch_source"] = watch,
            })!;
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader", Status = () => "busy",
                Model = () => new("Opus 5.6 · medium"), Folder = () => @"C:\work", Stage = () => now,
                Scheduled = () => [new(Of("t1", "Watch the new release", watch: "github-releases:o/r"), "Every 30 minutes", "next Mon 28 Dec 05:30", false),
                    new(Of("t2", "Morning report", "PAUSED"), "Every day at 09:00", "paused", false), new(Of("t3", "Evening report"), "Every day at 19:00", "a run waits for this thread", true)],
                OpenTask = (id, _) => done.Add("open " + id), RunTask = task => done.Add("run " + task.Id), PauseTask = task => done.Add("pause " + task.Id),
            };
            var (view, window) = WpfThread.Chat(file.File, width: 1100, height: 900, thread: thread);
            using (window)
            {
                Button Named(string name) => WpfThread.All<Button>(view).First(b => b.IsVisible && AutomationProperties.GetName(b).StartsWith(name, StringComparison.Ordinal));
                void Click(string name) => Named(name).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                void Look()
                {
                    view.StatusChanged();
                    view.UpdateLayout();
                }
                Click("Side column");
                try
                {
                    Look();
                    Assert.Equal(2, WpfThread.All<Button>(view).Count(b => b.IsVisible && AutomationProperties.GetName(b) == "Stage Folder ledger on the Disk page, Active, 3 of 9 criteria met"));
                    Save(view, "column", 1100, 900);
                    Click("Morning report");
                    var menu = Named("Morning report").ContextMenu!.Items.OfType<MenuItem>().ToList();
                    Assert.Equal(["Run now", "Resume"], menu.Select(m => m.Header as string));
                    foreach (var item in menu) item.RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent));
                    Assert.Equal(["open t2", "run t2", "pause t2"], done);
                    Assert.Equal(["Pause"], Named("Evening report").ContextMenu!.Items.OfType<MenuItem>().Select(m => m.Header as string)); // it waits already
                    Assert.NotNull(Named("Parser.cs").ContextMenu);
                    // Finished: the header's mark says so, and the line under the title goes.
                    now = stage with { Phase = StagePhase.Done };
                    Look();
                    Assert.Single(WpfThread.All<Button>(view), b => b.IsVisible && AutomationProperties.GetName(b).StartsWith("Stage ", StringComparison.Ordinal));
                }
                finally
                {
                    // Shared by all views.
                    Click("Side column");
                }
            }
        });
    }

    /// <summary>However long the stage's texts: a narrow tile shows its state, name and count, and the detail reaches its last button.</summary>
    [Fact]
    public void A_stage_with_long_texts_fits()
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var text = string.Join(' ', Enumerable.Repeat("A long line of the stage.", 300));
            var stage = new ThreadStage(42, "A stage with a name that is longer than any narrow tile is wide, by far", "https://github.com/Acme/Alpha/issues/42", StagePhase.Blocked,
                [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], text, text, text, null, DateTimeOffset.UtcNow);
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader", Status = () => "busy",
                Model = () => new("Opus 5.6 · medium"), Stage = () => stage,
            };
            var (view, window) = WpfThread.Chat(file.File, width: 400, height: 700, thread: thread);
            using (window)
            {
                view.StatusChanged();
                view.UpdateLayout();
                Save(view, "narrow-stage", 400, 700);
                foreach (var part in new[] { "■ Blocked", stage.Title, "3 of 9" })
                {
                    var shown = WpfThread.All<TextBlock>(view).First(t => t.IsVisible && t.Text == part);
                    Assert.InRange(shown.ActualWidth, 30, 400);
                    Assert.InRange(shown.TranslatePoint(new Point(shown.ActualWidth, 0), view).X, 30, 400);
                }

                var popup = StageMark.OpenDetail(view, stage);
                try
                {
                    popup.Child.UpdateLayout();
                    Assert.True(((FrameworkElement)popup.Child).ActualHeight < SystemParameters.WorkArea.Height);
                    var scroll = WpfThread.All<ScrollViewer>(popup.Child).First();
                    Assert.True(scroll.ScrollableHeight > 0);
                    scroll.ScrollToEnd();
                    scroll.UpdateLayout();
                    var open = WpfThread.All<Button>(popup.Child).Last();
                    Assert.InRange(open.TranslatePoint(new Point(0, open.ActualHeight), scroll).Y, 1, scroll.ActualHeight + 1);
                }
                finally
                {
                    popup.IsOpen = false;
                }
            }
        });
    }

    /// <summary>The header over a terminal, 400 wide, with all it can hold: the stage keeps its state, its count and a piece of its
    /// name, the buttons stay whole, and the meters show whole or not at all.</summary>
    [Theory]
    [InlineData(StagePhase.Active, 0, "▶", "Active", 400)]
    [InlineData(StagePhase.Active, 9, "▶", "Active ⚠", 400)]
    [InlineData(StagePhase.Blocked, 9, "■", "Blocked ⚠", 400)]
    [InlineData(StagePhase.Active, 9, "▶", "Active · ⚠ No update for 9 days", 1400)]
    [InlineData(StagePhase.Blocked, 9, "■", "Blocked · ⚠ No update for 9 days", 1400)]
    public void A_tile_header_keeps_the_stage(StagePhase phase, int days, string icon, string state, int width) => WpfThread.Run(() =>
    {
        var mark = new StageMark(Path.Combine(Path.GetTempPath(), "reframe-no-stage.json"));
        var header = new TileHeader("anthropic", "A thread with a long name of its own, longer than its tile", "busy", mark) { Background = (Brush)Application.Current.FindResource("surfaceBrush") };
        header.AddPill(300).Visibility = Visibility.Visible;
        var buttons = Enumerable.Range(0, 4).Select(_ => new Button { Style = (Style)Application.Current.FindResource("IconButton") }).ToList();
        buttons.Add(new Button { Content = "Chat", Width = 34 });
        buttons.ForEach(header.AddButton);
        var meters = new UsageMeters();
        header.AddExtra(meters.Element, whole: true);
        meters.Show(new SessionUsage(37, 2_400_000_000, 12, []));
        header.AddText(6).Text = @"~\projects\a folder with a long name";
        using var window = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("header", width, 30) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = header };
        header.UpdateLayout();
        var titleAlone = header.Title.ActualWidth;
        mark.Show(new ThreadStage(42, "Query planner reads the index", "https://github.com/Acme/Alpha/issues/42", phase,
            [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], null, null, null, null, DateTimeOffset.UtcNow.AddDays(-days).AddHours(-1)));
        header.UpdateLayout();
        Save(header, $"header-{width}-{phase}-{days}", width, 30);

        double Right(FrameworkElement e) => e.TranslatePoint(new Point(e.ActualWidth, 0), header).X;
        TextBlock Text(string text) => WpfThread.All<TextBlock>(mark).Single(t => t.IsVisible && t.Text == text);
        double Whole(TextBlock t) => new FormattedText(t.Text, System.Globalization.CultureInfo.InvariantCulture, FlowDirection.LeftToRight,
            new Typeface(t.FontFamily, t.FontStyle, t.FontWeight, t.FontStretch), t.FontSize, Brushes.Black, 1).Width;
        foreach (var part in new[] { icon, state, "3 of 9" }) Assert.InRange(Text(part).ActualWidth, Whole(Text(part)) - 3, width);
        Assert.InRange(Text("Query planner reads the index").ActualWidth, 24, 260);
        Assert.InRange(header.Title.ActualWidth, 24, titleAlone);
        Assert.True(Right(header.Title) <= mark.TranslatePoint(default, header).X);
        Assert.True(Right(Text("3 of 9")) <= Right(mark) + 0.5);
        Assert.All(buttons, b => Assert.True(b.ActualWidth >= 22 && Right(b) <= width && b.TranslatePoint(default, header).X >= Right(mark)));
        Assert.Equal(width > 1000, ((FrameworkElement)meters.Element.Parent).ActualWidth > 0);
    });

    internal static void Save(Visual what, string name, int width, int height)
    {
        if (Environment.GetEnvironmentVariable("REFRAME_PICTURES") is not { Length: > 0 } folder) return;
        Directory.CreateDirectory(folder);
        var picture = new RenderTargetBitmap(width, height, 96, 96, PixelFormats.Pbgra32);
        picture.Render(what);
        var encoder = new PngBitmapEncoder { Frames = { BitmapFrame.Create(picture) } };
        using var stream = File.Create(Path.Combine(folder, $"chat-{name}.png"));
        encoder.Save(stream);
    }

    /// <summary>A window with one, two and four tiles, each tile's column 736 and 860 wide (beside the box's margins).</summary>
    [Theory]
    [InlineData(736, 1)]
    [InlineData(736, 2)]
    [InlineData(736, 4)]
    [InlineData(860, 1)]
    [InlineData(860, 2)]
    [InlineData(860, 4)]
    public void Tiles_share_a_window(int column, int tiles)
    {
        using var file = Transcript();
        WpfThread.Run(() =>
        {
            var (across, down) = (tiles > 1 ? 2 : 1, tiles > 2 ? 2 : 1);
            var (width, height) = (column + 47, tiles > 2 ? 480 : 1000);
            var window = new UniformGrid { Columns = across, Rows = down };
            for (var n = 0; n < tiles; n++)
                window.Children.Add(new ChatView(new ChatThread
                {
                    Id = "thread" + n, Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Title = () => "Reader", Status = () => "busy", Model = () => new("Opus 5.6 · medium"),
                }) { Transcript = file.File });
            using var host = new System.Windows.Interop.HwndSource(new System.Windows.Interop.HwndSourceParameters("tiles", width * across, height * down) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = window };
            var pause = DateTime.UtcNow.AddMilliseconds(600);
            WpfThread.Until(() => DateTime.UtcNow > pause);
            window.UpdateLayout();
            foreach (ChatView view in window.Children)
            {
                Assert.Equal(width, view.ActualWidth);
                // The conversation and the message box are as wide as each other, and as the column.
                var box = WpfThread.All<TextBox>(view).Single(b => AutomationProperties.GetName(b) == "Message");
                Assert.InRange(((FrameworkElement)VisualTreeHelper.GetParent(VisualTreeHelper.GetParent(box))).ActualWidth, column - 40, column);
            }
            Save(window, $"tiles-{column}-{tiles}", width * across, height * down);
        });
    }
}
