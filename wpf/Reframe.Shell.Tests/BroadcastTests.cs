using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class BroadcastTests
{
    static readonly Dictionary<string, string> Statuses = new()
    {
        ["busy"] = "busy", ["bg"] = "background", ["idle"] = "idle", ["waiting"] = "waiting",
        ["starting"] = "starting", ["pausedIdle"] = "idle", ["pausedBusy"] = "busy", ["ended"] = "ended",
    };

    static List<Broadcast.Target> Targets(string kind, params string[] paused) =>
        Broadcast.Targets(kind, Statuses.Keys, id => Statuses[id], paused.ToHashSet());

    [Fact]
    public void PauseAsksThreadsAtWorkAndOnlyMarksTheOtherRunningOnes()
    {
        Assert.Equal(
            [new("busy", true), new("bg", false), new("idle", false, Quiet: true), new("waiting", false, Quiet: true),
             new("starting", false, Quiet: true), new("pausedIdle", false, Quiet: true), new("pausedBusy", true)],
            Targets(Broadcast.Pause));
        // One already paused and stopped is left as it is; one still at work is asked again; an ended one is not paused.
        Assert.DoesNotContain(Targets(Broadcast.Pause, "pausedIdle", "pausedBusy"), t => t.SessionId is "pausedIdle" or "ended");
        Assert.Contains(new Broadcast.Target("pausedBusy", true), Targets(Broadcast.Pause, "pausedBusy"));
    }

    [Fact]
    public void ContinueGoesToEveryPausedThreadWhateverItDoes()
    {
        // A restart keeps the pause, and a paused thread still busy or asking a question is continued too (typed in
        // when it can take it); an ended one is only unmarked.
        Assert.Equal(
            [new("waiting", false), new("pausedIdle", false), new("pausedBusy", false), new("ended", false, Quiet: true)],
            Targets(Broadcast.Continue, "pausedIdle", "pausedBusy", "waiting", "ended"));
        Assert.Empty(Targets(Broadcast.Continue));
    }

    [Fact]
    public void ThePauseIsKeptInTheState()
    {
        var state = AppState.CreateDefault();
        state.Sessions["a"] = new SessionRecord { Id = "a", ClaudeSessionId = "c", Cwd = @"D:\p", PausedAt = 1765850402000 };
        state.Sessions["b"] = new SessionRecord { Id = "b", ClaudeSessionId = "d", Cwd = @"D:\p" };

        var again = StateParser.Parse(StateJson.ToText(state)).State!;

        Assert.Equal(1765850402000d, again.Sessions["a"].PausedAt);
        Assert.Null(again.Sessions["b"].PausedAt);
        Assert.False(StateJson.Write(again)["sessions"]!["b"]!.AsObject().ContainsKey("pausedAt"));
    }

    [Fact]
    public void TheUsersPromptIsToldWhenSentOnly()
    {
        var id = "paused-" + Guid.NewGuid().ToString("N");
        var told = 0;
        void Note(string s)
        {
            if (s == id) told++;
        }
        InputGuard.Sent += Note;
        try
        {
            InputGuard.NoteUser(id, "go on", DateTimeOffset.Now);
            InputGuard.NoteUser(id, "\u001b\r", DateTimeOffset.Now);
            Assert.Equal(0, told);
            InputGuard.NoteUser(id, "\r", DateTimeOffset.Now);
            Assert.Equal(1, told);
        }
        finally
        {
            InputGuard.Sent -= Note;
        }
    }

    [Fact]
    public void HeldMessagesOfAPausedThreadDoNotExpire()
    {
        var now = DateTimeOffset.Now;
        var old = (now - LongMessages.KeepFor - TimeSpan.FromHours(1)).ToUnixTimeMilliseconds();
        var held = new List<HeldMessage>
        {
            new("paused", "P", "", "Reframe", "a", old),
            new("other", "O", "", "Reframe", "b", old),
            new("released", "R", "", "Reframe", "c", old, KeptSince: now.ToUnixTimeMilliseconds()),
        };
        var expired = HeldMessages.TakeExpired(held, now, m => m.TargetId == "paused");
        Assert.Equal(["other"], expired.Select(m => m.TargetId));
        Assert.Equal(["paused", "released"], held.Select(m => m.TargetId));
    }

    [Theory]
    [InlineData(Broadcast.Cleanup)]
    [InlineData(Broadcast.Custom)]
    public void OtherMessagesGoToEveryThreadThatCanBeTypedInto(string kind)
    {
        var targets = Targets(kind);
        Assert.Equal(["busy", "bg", "idle", "pausedIdle", "pausedBusy"], targets.Select(t => t.SessionId));
        Assert.Equal(["busy", "pausedBusy"], targets.Where(t => t.Interrupt).Select(t => t.SessionId));
    }

    [Fact]
    public void TheResultTellsForHowManyThreadsItWaits()
    {
        Assert.Equal("custom sent to 3 of 3 threads", Broadcast.Result(Broadcast.Custom, 3, 3, 0));
        Assert.Equal("cleanup sent to 1 of 2 threads; it waits for 1 thread until its prompt is free", Broadcast.Result(Broadcast.Cleanup, 1, 2, 1));
        Assert.Equal("custom sent to 0 of 2 threads; it waits for 2 threads until their prompts are free", Broadcast.Result(Broadcast.Custom, 0, 2, 2));
        Assert.Equal("pause sent to 0 of 1 thread; 1 paused without being asked to stop, as its prompt is not free", Broadcast.Result(Broadcast.Pause, 0, 1, 1));
        // One that asks something would take it as the answer.
        Assert.False(Broadcast.Takes("waiting"));
        Assert.True(Broadcast.Takes("busy"));
    }

    [Fact]
    public void PresetsHaveTheirTextsAndQuestions()
    {
        Assert.Contains("safe pause point", Broadcast.TextOf(Broadcast.Pause));
        Assert.Contains("continue now", Broadcast.TextOf(Broadcast.Continue));
        Assert.Contains("input request", Broadcast.TextOf(Broadcast.Cleanup));
        Assert.Null(Broadcast.TextOf(Broadcast.Custom));
        Assert.StartsWith("Pause 1 thread?", Broadcast.Question(Broadcast.Pause, 1));
        Assert.Equal("No thread is paused.", Broadcast.NoTarget(Broadcast.Continue));
        Assert.Equal("Send the message to 3 threads?", Broadcast.Question(Broadcast.Custom, 3));
        Assert.Equal("\u0002", Broadcast.Background);
    }
}
