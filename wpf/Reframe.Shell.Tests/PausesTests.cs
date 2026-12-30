using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Interop;
using System.Windows.Media;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What is shown of a thread's pause, and that every end of one changes it (docs/pause-display-spec.md).</summary>
[Collection("theme")]
public class PausesTests
{
    static readonly DateTimeOffset Now = new(new DateTime(2026, 12, 30, 10, 16, 0, DateTimeKind.Local));
    static double Ms(DateTimeOffset at) => at.ToUnixTimeMilliseconds();
    static DateTimeOffset At(int day, int hour, int minute) => new(new DateTime(2026, 12, day, hour, minute, 0, DateTimeKind.Local));

    [Theory]
    [InlineData("busy", PauseState.Pausing, "\u23F8 Pausing, asked at 04:13", false)]
    [InlineData("starting", PauseState.Pausing, "\u23F8 Pausing, asked at 04:13", false)]
    [InlineData("background", PauseState.Pausing, "\u23F8 Pausing, asked at 04:13", false)]
    [InlineData("idle", PauseState.Paused, "\u23F8 Paused since 04:13", true)]
    [InlineData("ended", PauseState.Paused, "\u23F8 Paused since 04:13", true)]
    // One that asks something, or could not start, keeps its own icon.
    [InlineData("waiting", PauseState.Paused, "\u23F8 Paused since 04:13", false)]
    [InlineData("error", PauseState.Paused, "\u23F8 Paused since 04:13", false)]
    public void APausedThreadSaysWhetherItStillWorks(string status, PauseState state, string line, bool icon)
    {
        // A Resumed of a moment ago does not count any more.
        var shown = Pauses.Of(status, Ms(At(30, 4, 13)), false, Now, Now)!;
        Assert.Equal((state, line, icon), (shown.State, shown.Line, shown.Icon));
    }

    [Fact]
    public void AContinueThatWaitsWinsOverWhatTheThreadDoes()
    {
        Assert.Equal(new(PauseState.Continuing, "Continuing, waits for its turn", true), Pauses.Of("idle", Ms(At(30, 4, 13)), true, null, Now));
        Assert.Equal(new(PauseState.Continuing, "Continuing, waits for its turn", false), Pauses.Of("busy", Ms(At(30, 4, 13)), true, null, Now));
    }

    [Fact]
    public void TheTextHasTheDayWhenItWasNotToday()
    {
        Assert.Equal("Paused since 29 Dec 23:59", Pauses.Of("idle", Ms(At(29, 23, 59)), false, null, Now)!.Text);
        Assert.Equal("Pausing, asked at 29 Dec 23:59", Pauses.Of("busy", Ms(At(29, 23, 59)), false, null, At(30, 0, 1))!.Text);
        Assert.Equal("Paused since 00:00", Pauses.Of("idle", Ms(At(30, 0, 0)), false, null, Now)!.Text);
    }

    [Fact]
    public void ResumedIsShownForTwoMinutes()
    {
        Assert.Equal(new(PauseState.Resumed, "Resumed at 10:16", false), Pauses.Of("busy", null, false, Now, Now.AddSeconds(119)));
        Assert.Null(Pauses.Of("busy", null, false, Now, Now.AddMinutes(2)));
        Assert.Null(Pauses.Of("idle", null, false, null, Now));
    }

    [Fact]
    public void TheTopBarCountsTheThreads()
    {
        Assert.Null(Pauses.Summary([], []));
        var paused = Enumerable.Range(1, 31).Select(n => ($"T{n}", PauseState.Paused)).ToList();
        Assert.Equal("31 paused", Pauses.Summary(paused, [])!.Text);
        for (var n = 0; n < 4; n++) paused[n] = (paused[n].Item1, PauseState.Pausing);
        var pausing = Pauses.Summary(paused, [])!;
        Assert.Equal(("31 paused · 4 still at work", "\u23F8 31"), (pausing.Text, pausing.Short));
        Assert.Contains("Asked to pause, still at work: T1, T2, T3, T4", pausing.Tooltip);

        var continuing = paused.Skip(12).Select(t => (t.Item1, PauseState.Continuing)).ToList();
        var twelve = paused.Take(12).Select(t => t.Item1).ToList();
        var half = Pauses.Summary(continuing, twelve)!;
        Assert.Equal(("12 of 31 continued", "\u25B7 12/31"), (half.Text, half.Short));
        Assert.Equal("31 continued", Pauses.Summary([], [.. paused.Select(t => t.Item1)])!.Text);
        // Continue for one of them: the others are still paused.
        Assert.Equal("2 paused · 0 of 1 continued", Pauses.Summary([("a", PauseState.Paused), ("b", PauseState.Paused), ("c", PauseState.Continuing)], [])!.Text);
        Assert.Equal("1 paused\n\nPaused: a", Pauses.Summary([("a", PauseState.Paused)], [])!.Tooltip);
    }

    [Fact]
    public void TheThreadListTellsWhenItWasPaused()
    {
        Assert.Null(Pauses.Iso(null));
        Assert.Equal(At(30, 4, 13), DateTimeOffset.Parse(Pauses.Iso(Ms(At(30, 4, 13)))!, System.Globalization.CultureInfo.InvariantCulture));
    }

    // ---------- the shell ----------

    /// <summary>A shell with the threads a (asks something, so that a Continue has to wait) and b (ended).</summary>
    static ShellController Shell()
    {
        var fixture = VisualFixture.Parse("""
            { "sessions": [
              { "id": "a", "claudeSessionId": "ca", "name": "A", "project": "p", "status": "waiting" },
              { "id": "b", "claudeSessionId": "cb", "name": "B", "project": "p", "ended": true } ] }
            """, @"C:\home", Ms(DateTimeOffset.Now));
        return new ShellController { Fixture = fixture, State = fixture.State };
    }

    static PauseState? Of(ShellController shell, string id) => shell.PauseOf(id)?.State;

    [Fact]
    public void EveryEndOfAPauseIsShown() => WpfThread.Run(() =>
    {
        var shell = Shell();
        Assert.Null(shell.PauseOf("a"));
        Assert.Null(shell.PauseCounts());

        shell.SetPaused("a", true, "Pause");
        Assert.Equal(PauseState.Paused, Of(shell, "a"));
        shell.Fixture!.Statuses["a"] = "busy";
        Assert.Equal(PauseState.Pausing, Of(shell, "a"));
        Assert.Equal("1 paused · 1 still at work", shell.PauseCounts()!.Text);
        shell.Fixture.Statuses["a"] = "waiting";

        shell.Continue("a", Broadcast.ContinueText);
        Assert.Equal(PauseState.Continuing, Of(shell, "a"));
        Assert.Equal("0 of 1 continued", shell.PauseCounts()!.Text);

        // A new Pause while Continue waits.
        shell.SetPaused("a", true, "Pause");
        Assert.Equal(PauseState.Paused, Of(shell, "a"));

        // Its Continue is typed in; then paused again.
        shell.Continue("a", Broadcast.ContinueText);
        shell.SetPaused("a", false, "its Continue was typed in", continued: true);
        Assert.Equal(PauseState.Resumed, Of(shell, "a"));
        Assert.Equal("1 continued", shell.PauseCounts()!.Text);
        shell.SetPaused("a", true, "Pause");
        Assert.Equal(PauseState.Paused, Of(shell, "a"));
        Assert.Equal("1 paused", shell.PauseCounts()!.Text);

        // The user's own prompt: they see it themselves.
        shell.SetPaused("a", false, "the user sent a prompt in it");
        Assert.Null(shell.PauseOf("a"));
        Assert.Null(shell.PauseCounts());

        // An ended thread stays paused until Continue, which types nothing into it.
        shell.SetPaused("b", true, "Pause");
        Assert.Equal(PauseState.Paused, Of(shell, "b"));
        shell.SetPaused("b", false, "Continue: its thread has ended", continued: true);
        Assert.Null(shell.PauseOf("b"));
        Assert.Equal("1 continued", shell.PauseCounts()!.Text);
    });

    [Fact]
    public void ARestartKeepsThePauseAndTheContinueThatWaits() => WpfThread.Run(() =>
    {
        var before = Shell();
        before.SetPaused("a", true, "Pause");
        before.SetPaused("b", true, "Pause");
        var after = Shell();
        after.State = StateParser.Parse(StateJson.ToText(before.State)).State!;
        var held = Path.Combine(ShellController.MessagesDir, "held.json");
        try
        {
            HeldMessages.Save(held, [new HeldMessage("a", "A", "", "Reframe", Broadcast.ContinueText, 1, Continues: true)]);
            Assert.Equal(PauseState.Continuing, Of(after, "a"));
            Assert.Equal(PauseState.Paused, Of(after, "b"));
            Assert.Equal("1 paused · 0 of 1 continued", after.PauseCounts()!.Text);
        }
        finally
        {
            File.Delete(held);
        }
    });

    [Fact]
    public void AnotherThreadIsToldThePauseWithTheStatus() => WpfThread.Run(() =>
    {
        var shell = Shell();
        string Told() => shell.StateOf(shell.State.Sessions["a"]);
        var before = Told();
        Assert.DoesNotContain("(", before);
        shell.SetPaused("a", true, "Pause");
        Assert.Equal($"{before} ({shell.PauseOf("a")!.Text})", Told());
        Assert.Contains("(Paused since ", Told());
        shell.Continue("a", Broadcast.ContinueText);
        Assert.Equal($"{before} (Continuing, waits for its turn)", Told());
        shell.SetPaused("a", false, "its Continue was typed in", continued: true);
        Assert.StartsWith($"{before} (Resumed at ", Told());
        // The user's own prompt: nothing to tell any more.
        shell.SetPaused("a", true, "Pause");
        shell.SetPaused("a", false, "the user sent a prompt in it");
        Assert.Equal(before, Told());
    });

    [Fact]
    public void ThreadsOfOneNameAreToldApartWithTheirPause() => WpfThread.Run(() =>
    {
        var shell = Shell();
        string Told() => shell.Candidates([shell.State.Sessions["a"], shell.State.Sessions["b"]]);
        var before = Told();
        Assert.Matches(@"^\[a\] \(\w+, (running|ended)\), \[b\] \(\w+, (running|ended)\)$", before);
        shell.SetPaused("b", true, "Pause");
        // Only the paused one says so.
        Assert.Equal($"{before[..^1]} ({shell.PauseOf("b")!.Text}))", Told());
        shell.SetPaused("b", false, "the user sent a prompt in it");
        Assert.Equal(before, Told());
    });

    [Fact]
    public void TheTimerStopsWithTheLastPausedThread() => WpfThread.Run(() =>
    {
        var shell = Shell();
        void Remove(string conversation)
        {
            ChatHistory.WithoutHistory(shell.State, conversation);
            shell.Saved();
        }
        shell.SetPaused("a", true, "Pause");
        shell.SetPaused("b", true, "Pause");
        WpfThread.Until(() => shell.pauseTimer is { IsEnabled: true });
        var until = shell.pauseTimer!.Interval;
        Remove("cb");
        Assert.True(shell.pauseTimer.IsEnabled);
        Assert.InRange(shell.pauseTimer.Interval, until - TimeSpan.FromSeconds(30), until);
        Remove("ca");
        Assert.False(shell.pauseTimer.IsEnabled);

        // One resumed a moment ago, removed before its two minutes are over.
        shell = Shell();
        shell.SetPaused("a", true, "Pause");
        shell.SetPaused("a", false, "its Continue was typed in", continued: true);
        WpfThread.Until(() => shell.pauseTimer is { IsEnabled: true });
        Remove("ca");
        Assert.False(shell.pauseTimer!.IsEnabled);
        Assert.Null(shell.PauseCounts());
    });

    // ---------- the controls ----------

    static HwndSource Window(UIElement content, int width, int height) =>
        new(new HwndSourceParameters("pauses", width, height) { WindowStyle = unchecked((int)0x80000000) }) { RootVisual = (Visual)content };

    [Fact]
    public void ARowFollowsItsPauseInPlaceAndTheListStaysWhereItIs() => WpfThread.Run(() =>
    {
        var fixture = VisualFixture.Parse($$"""
            { "sessions": [{{string.Join(",", Enumerable.Range(10, 30).Select(n => $$"""{ "id": "s{{n}}", "claudeSessionId": "c{{n}}", "name": "Thread {{n}} with a name that is long enough for two lines", "project": "p", "status": "idle", "usedSecondsAgo": {{n}} }"""))}}] }
            """, @"C:\home", Ms(DateTimeOffset.Now));
        var list = SessionListBuilder.BuildAsync(fixture.Sources(), "", SessionListBuilder.Page).GetAwaiter().GetResult();
        PauseDisplay? pause = null;
        var sidebar = new SessionSidebar { Pause = _ => pause, BackgroundText = _ => pause?.Line };
        using var window = Window(sidebar, 270, 500);
        sidebar.Show(SidebarView.Build(list, fixture.Now));
        sidebar.UpdateLayout();
        sidebar.Scroll.ScrollToVerticalOffset(700);
        sidebar.UpdateLayout();
        var rows = WpfThread.All<ListBoxItem>(sidebar).ToList();
        double Y(ListBoxItem row) => row.TranslatePoint(default, sidebar.Scroll).Y;
        var inView = rows.First(r => Y(r) >= 0);
        var was = Y(inView);
        var name = AutomationProperties.GetName(inView);
        var height = sidebar.Scroll.ExtentHeight;

        pause = Pauses.Of("idle", Ms(DateTimeOffset.Now), false, null, DateTimeOffset.Now);
        sidebar.UpdateBackground();
        sidebar.UpdateLayout();
        Assert.Equal(rows, WpfThread.All<ListBoxItem>(sidebar));
        Assert.Equal((was, height), (Y(inView), sidebar.Scroll.ExtentHeight));
        Assert.Equal($"{name}, {pause!.Text}", AutomationProperties.GetName(inView));
        Assert.Contains(WpfThread.All<TextBlock>(inView), t => t.IsVisible && t.Text == pause.Line && (string)t.ToolTip == pause.Line);
        var dot = WpfThread.All<StatusDot>(inView).Single();
        Assert.True(dot.Paused);
        Assert.Equal(pause.Line, dot.ToolTip);

        pause = null;
        sidebar.UpdateBackground();
        sidebar.UpdateLayout();
        Assert.Equal((was, height), (Y(inView), sidebar.Scroll.ExtentHeight));
        Assert.Equal(name, AutomationProperties.GetName(inView));
        Assert.False(dot.Paused);
        Assert.Equal(StatusDot.Describe("idle"), dot.ToolTip);
    });

    /// <summary>With the buttons a tile has: each lies whole in the header, clear of everything else, and is hit at its middle.</summary>
    [Theory]
    [InlineData(250, false)]
    [InlineData(250, true)]
    [InlineData(400, false)]
    [InlineData(400, true)]
    [InlineData(640, false)]
    [InlineData(640, true)]
    public void ATileHeaderKeepsItsButtonsAndThePause(int width, bool staged) => WpfThread.Run(() =>
    {
        foreach (var name in new[] { "A", "A thread with a long name of its own, longer than its tile" })
            foreach (var chat in new[] { false, true })
            {
                var stage = new StageMark(Path.Combine(Path.GetTempPath(), "reframe-no-stage.json"));
                var header = new TileHeader("anthropic", name, "idle", stage) { Background = (Brush)Application.Current.FindResource("surfaceBrush") };
                var toggle = MainWindow.ChatToggle();
                MainWindow.ShowToggle(toggle, chat);
                Button[] buttons = [MainWindow.TileButton("close", "End session", ""), MainWindow.TileButton("collapse", "Collapse", ""), MainWindow.TileButton("zoom", "Zoom", ""), toggle];
                foreach (var button in buttons) header.AddButton(button);
                header.AddText(6).Text = @"~\projects\a folder with a long name";
                using var window = Window(header, width, 30);
                if (staged)
                    stage.Show(new ThreadStage(42, "Query planner reads the index", "https://github.com/Acme/Alpha/issues/42", StagePhase.Active,
                        [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], null, null, null, null, DateTimeOffset.UtcNow));

                Rect Place(FrameworkElement e) => e.TransformToAncestor(header).TransformBounds(new Rect(e.RenderSize));
                void Check(string when)
                {
                    header.UpdateLayout();
                    FrameworkElement[] others = [header.Dot, header.Title, header.Pause, stage];
                    foreach (var button in buttons)
                    {
                        var (at, about) = (Place(button), $"{when}, {width}, {name}, {AutomationProperties.GetName(button)}: {Place(button)}");
                        Assert.True(at.Width >= 22 && at.Left >= 0 && at.Right <= width + 0.01, about);
                        Assert.Null(LayoutInformation.GetLayoutClip(button));
                        foreach (var other in others.Concat(buttons).Where(o => o != button && o.IsVisible))
                            Assert.True(Rect.Intersect(at, Place(other)) is { IsEmpty: true } or { Width: < 0.01 }, $"{about} over {other} {Place(other)}");
                        var hit = VisualTreeHelper.HitTest(header, new Point(at.X + at.Width / 2, at.Y + at.Height / 2))?.VisualHit;
                        Assert.True(hit == button || hit is not null && button.IsAncestorOf(hit), about);
                    }
                }
                header.UpdateLayout();
                var before = header.Title.ActualWidth;
                // Without a stage a long title takes its 40% whatever the buttons need: as it was before there were pauses.
                if (staged || name == "A" || width > 300) Check("not paused");
                header.Dot.Paused = true;
                header.ShowPause("\u23F8 Paused since 29 Dec 23:59", "Paused since 29 Dec 23:59");
                Check("paused");
                ChatPicturesTests.Save(header, $"header-paused-{width}{(staged ? "-stage" : "")}{(name == "A" ? "-short" : "")}{(chat ? "-terminal" : "")}", width, 30);
                Assert.StartsWith("\u23F8", header.Pause.Text);
                Assert.InRange(header.Pause.ActualWidth, 8, width);
                Assert.Equal("Paused since 29 Dec 23:59", header.Pause.ToolTip);
                if (width == 640) Assert.Equal("\u23F8 Paused since 29 Dec 23:59", header.Pause.Text);
                if (width == 250) Assert.Equal("\u23F8", header.Pause.Text);
                header.ShowPause(null, null);
                header.UpdateLayout();
                Assert.Equal(before, header.Title.ActualWidth);
            }
    });

    /// <summary>At every width that has room for the buttons and the sign, each of them is whole: no width between two steps loses one.</summary>
    [Theory]
    [InlineData(false, false)]
    [InlineData(false, true)]
    [InlineData(true, false)]
    [InlineData(true, true)]
    public void ATileHeaderShowsTheSignAtEveryWidth(bool staged, bool chat) => WpfThread.Run(() =>
    {
        var stage = new StageMark(Path.Combine(Path.GetTempPath(), "reframe-no-stage.json"));
        var header = new TileHeader("anthropic", "A thread with a long name of its own, longer than its tile", "idle", stage);
        var toggle = MainWindow.ChatToggle();
        MainWindow.ShowToggle(toggle, chat);
        Button[] buttons = [MainWindow.TileButton("close", "End session", ""), MainWindow.TileButton("collapse", "Collapse", ""), MainWindow.TileButton("zoom", "Zoom", ""), toggle];
        foreach (var button in buttons) header.AddButton(button);
        header.AddText(6).Text = @"~\projects\a folder with a long name";
        using var window = Window(header, 460, 30);
        if (staged)
            stage.Show(new ThreadStage(42, "Query planner reads the index", "https://github.com/Acme/Alpha/issues/42", StagePhase.Active,
                [.. Enumerable.Range(1, 9).Select(n => new StageCriterion($"L{n} A criterion", n <= 3))], null, null, null, null, DateTimeOffset.UtcNow));
        Rect Place(FrameworkElement e) => e.TransformToAncestor(header).TransformBounds(new Rect(e.RenderSize));
        foreach (var line in new[] { "\u23F8 Pausing, asked at 29 Dec 23:59", "\u23F8 Paused since 29 Dec 23:59", "\u25B7 Continuing, waits for its turn", "\u25B6 Resumed at 23:59" })
        {
            var alone = new TextBlock { Style = (Style)Application.Current.FindResource("Text12"), Text = line[..1] };
            alone.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
            var sign = alone.DesiredSize.Width;
            Assert.InRange(sign, 5, 30);
            header.ShowPause(line, line[2..]);
            header.Width = 460;
            header.UpdateLayout();
            for (var width = (int)Math.Ceiling(buttons.Sum(b => b.DesiredSize.Width) + sign); width <= 460; width++)
            {
                header.Width = width;
                header.UpdateLayout();
                var (at, about) = (Place(header.Pause), $"{line} at {width}: \"{header.Pause.Text}\" {Place(header.Pause)}");
                Assert.True(header.Pause.IsVisible && header.Pause.Text.StartsWith(line[..1], StringComparison.Ordinal), about);
                Assert.True(at.Width >= sign - 0.05 && at.Left >= 0 && LayoutInformation.GetLayoutClip(header.Pause) is null, about);
                foreach (var button in buttons)
                {
                    var place = Place(button);
                    Assert.True(place.Width >= 22 && place.Left >= at.Right - 0.05 && place.Right <= width + 0.05 && LayoutInformation.GetLayoutClip(button) is null,
                        $"{about}, {AutomationProperties.GetName(button)} {place}");
                }
                foreach (var other in new FrameworkElement[] { header.Dot, header.Title }.Where(o => o.IsVisible))
                    Assert.True(Place(other).Right <= at.Left + 0.05, $"{about} under {other} {Place(other)}");
            }
        }
        // What gave way is back without a pause.
        header.Width = 130;
        header.UpdateLayout();
        header.ShowPause(null, null);
        header.UpdateLayout();
        Assert.True(header.Dot.IsVisible);
        Assert.Equal(6, header.Title.Margin.Left);
    });

    /// <summary>The window's own top bar: the counts never bring its two groups closer than they are without them, and are never gone.</summary>
    [Fact]
    public void TheTopBarHasRoomForWhatItSays() => WpfThread.Run(() =>
    {
        var shell = Shell();
        var window = new MainWindow(shell, null);
        shell.CaptureWindow = window;
        var root = (FrameworkElement)window.Content;
        window.Content = null;
        using var popup = DiagCapture.Host(root);
        Button Named(string name) => WpfThread.All<Button>(root).First(b => AutomationProperties.GetName(b).StartsWith(name, StringComparison.Ordinal));
        double Overlap()
        {
            var (tiled, clock) = (Named("Tiled view"), Named("Scheduled tasks"));
            return Math.Max(0, tiled.TranslatePoint(new Point(tiled.ActualWidth, 0), root).X - clock.TranslatePoint(default, root).X);
        }
        void Wide(int width)
        {
            root.Width = width;
            root.UpdateLayout();
            WpfThread.Yield();
            root.UpdateLayout();
        }
        // The text shown, or "marks" when the buttons say it.
        string Form()
        {
            var counts = shell.PauseCounts()!;
            if (WpfThread.All<TextBlock>(root).SingleOrDefault(t => t.IsVisible && AutomationProperties.GetName(t) == counts.Text) is { } text)
            {
                Assert.Contains(text.Text, new[] { counts.Text, counts.Short });
                return text.Text;
            }
            foreach (var (button, part) in new[] { ("Pause threads", counts.Held), ("Continue threads", counts.Continued) })
            {
                Assert.Equal(part is null ? button : $"{button}, {part}", AutomationProperties.GetName(Named(button)));
                Assert.Equal(part is not null, WpfThread.All<System.Windows.Shapes.Ellipse>(Named(button)).Single().IsVisible);
                if (part is not null) Assert.Contains(counts.Tooltip, ((TextBlock)Named(button).ToolTip).Text);
            }
            return "marks";
        }
        int[] widths = [1280, 1240, 640];
        var without = widths.ToDictionary(w => w, w => { Wide(w); return Overlap(); });
        Assert.Equal((0, 0), (without[1280], without[1240]));

        shell.SetPaused("b", true, "Pause");
        void Check()
        {
            foreach (var width in widths)
            {
                Wide(width);
                var form = Form();
                Assert.True(Math.Abs(Overlap() - without[width]) < 0.01, $"{width}: {form} covers {Overlap()} instead of {without[width]}");
            }
            // The same form whichever way the width came about, and it stays.
            string At(int width)
            {
                Wide(width);
                var form = Form();
                shell.CaptureWindow!.PausesChanged([]);
                root.UpdateLayout();
                Assert.Equal(form, Form());
                return form;
            }
            int[] some = [.. Enumerable.Range(0, 16).Select(n => 1200 + 5 * n)];
            var up = some.Select(At).ToList();
            var down = some.Reverse().Select(At).Reverse().ToList();
            Assert.Equal(up, down);
            Assert.Contains("marks", up);
        }
        Check();
        shell.SetPaused("a", true, "Pause");
        shell.Continue("a", Broadcast.ContinueText);
        WpfThread.Yield();
        Assert.Equal("1 paused · 0 of 1 continued", shell.PauseCounts()!.Text);
        Check();

        shell.SetPaused("a", false, "the user sent a prompt in it");
        shell.SetPaused("b", false, "the user sent a prompt in it");
        Wide(640);
        Assert.Equal("Pause threads", AutomationProperties.GetName(Named("Pause threads")));
        shell.CaptureWindow = null;
    });

    [Fact]
    public void TheChatViewSaysItAndContinues()
    {
        using var file = new SyntheticTranscript().You("u", "Go.").Says("a", "Done so far.");
        WpfThread.Run(() =>
        {
            PauseDisplay? pause = null;
            var (below, continued) = (0, 0);
            var thread = new ChatThread
            {
                Id = "thread", Drafts = WpfThread.Drafts(), Conversation = () => "conversation", Provider = () => "anthropic", Status = () => "idle",
                Pause = () => pause, PausedBelow = () => below, Continue = () => ++continued > 0,
            };
            var (view, window) = WpfThread.Chat(file.File, thread: thread);
            using (window)
            {
                List<string> Texts()
                {
                    view.StatusChanged();
                    view.UpdateLayout();
                    return [.. WpfThread.All<TextBlock>(view).Where(t => t.IsVisible).Select(t => t.Text)];
                }
                Button? Continue() => WpfThread.All<Button>(view).SingleOrDefault(b => b.IsVisible && AutomationProperties.GetName(b) == "Continue");
                Texts();
                Assert.Null(Continue());

                var now = DateTimeOffset.Now;
                foreach (var (status, waits) in new[] { ("busy", false), ("idle", false), ("idle", true) })
                {
                    pause = Pauses.Of(status, Ms(now), waits, null, now);
                    below = 3;
                    var texts = Texts();
                    Assert.Contains(pause!.Text, texts);
                    Assert.Contains("3 paused", texts);
                    // Only paused threads: nothing to fold.
                    Assert.DoesNotContain(WpfThread.All<Button>(view), b => AutomationProperties.GetName(b).StartsWith("3 paused", StringComparison.Ordinal));
                    ChatPicturesTests.Save(view, $"card-{pause.State}", 900, 900);
                }
                Continue()!.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
                Assert.Equal(1, continued);

                (pause, below) = (Pauses.Of("idle", null, false, now, now), 0);
                Assert.DoesNotContain("3 paused", Texts());
                Assert.Null(Continue());
            }
        });
    }

    [Fact]
    public void TheStripCountsThePausedThreadsBelow()
    {
        SessionRecord Record(string id, string? openedBy, double? pausedAt = null) => new() { Id = id, ClaudeSessionId = "c" + id, Cwd = @"C:\p", Name = id, OpenedBy = openedBy, PausedAt = pausedAt };
        var sessions = new[] { Record("root", null, 1), Record("a", "root", 1), Record("b", "a", 1), Record("c", "root"), Record("other", null, 1) }.ToDictionary(s => s.Id);
        Assert.Equal(2, WorkingThreads.PausedBelow("root", sessions));
        var working = WorkingThreads.Select("root", sessions, _ => "busy");
        Assert.Equal("1 thread at work · 2 paused", WorkingThreads.Summary(working, null, 2));
        Assert.Equal("2 paused", WorkingThreads.Summary([], null, 2));
    }
}
