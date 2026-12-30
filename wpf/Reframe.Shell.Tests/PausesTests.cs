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

    [Theory]
    [InlineData(400)]
    [InlineData(640)]
    public void ATileHeaderKeepsThePauseAndItsButtons(int width) => WpfThread.Run(() =>
    {
        var header = new TileHeader("anthropic", "A thread with a long name of its own, longer than its tile", "idle", new StageMark(Path.Combine(Path.GetTempPath(), "reframe-no-stage.json")))
        {
            Background = (Brush)Application.Current.FindResource("surfaceBrush"),
        };
        var buttons = Enumerable.Range(0, 5).Select(_ => new Button { Style = (Style)Application.Current.FindResource("IconButton") }).ToList();
        buttons.ForEach(header.AddButton);
        header.Dot.Paused = true;
        header.Pause.Text = "\u23F8 Paused since 04:13";
        header.Pause.Visibility = Visibility.Visible;
        using var window = Window(header, width, 30);
        header.UpdateLayout();
        ChatPicturesTests.Save(header, $"header-paused-{width}", width, 30);
        double Right(FrameworkElement e) => e.TranslatePoint(new Point(e.ActualWidth, 0), header).X;
        Assert.InRange(header.Pause.ActualWidth, 72, width);
        Assert.InRange(header.Title.ActualWidth, 24, width);
        Assert.All(buttons, b => Assert.True(b.ActualWidth >= 22 && Right(b) <= width && b.TranslatePoint(default, header).X >= Right(header.Pause)));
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
