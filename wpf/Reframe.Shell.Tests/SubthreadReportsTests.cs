using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class SubthreadReportsTests
{
    static readonly DateTimeOffset Stop = new(2026, 12, 5, 12, 0, 0, TimeSpan.Zero);

    [Fact]
    public void A_message_just_before_the_stop_is_the_report()
    {
        Assert.True(SubthreadReports.Reported(Stop.AddSeconds(-5), Stop));
        Assert.True(SubthreadReports.Reported(Stop - SubthreadReports.FinalWindow, Stop));
    }

    [Fact]
    public void No_message_or_an_early_progress_note_is_not()
    {
        Assert.False(SubthreadReports.Reported(null, Stop));
        Assert.False(SubthreadReports.Reported(Stop.AddMinutes(-10), Stop));
    }

    [Fact]
    public void Restores_only_awaited_subthreads_whose_opener_exists()
    {
        var state = AppState.CreateDefault();
        foreach (var id in new[] { "lead", "child", "orphan", "done" })
            state.Sessions[id] = new SessionRecord { Id = id, ClaudeSessionId = "c-" + id, Cwd = @"D:\p" };
        state.Sessions["child"].OpenedBy = "lead";
        state.Sessions["child"].AwaitsReport = true;
        state.Sessions["orphan"].OpenedBy = "gone";
        state.Sessions["orphan"].AwaitsReport = true;
        state.Sessions["done"].OpenedBy = "lead";

        Assert.Equal(new[] { ("child", "lead") }, SubthreadReports.Awaited(state).ToArray());
    }

    [Fact]
    public void The_wait_survives_a_save()
    {
        var state = AppState.CreateDefault();
        state.Sessions["child"] = new SessionRecord { Id = "child", ClaudeSessionId = "c", Cwd = @"D:\p", OpenedBy = "lead", AwaitsReport = true };
        state.Sessions["other"] = new SessionRecord { Id = "other", ClaudeSessionId = "o", Cwd = @"D:\p" };

        var again = StateParser.Parse(StateJson.ToText(state)).State!;

        Assert.True(again.Sessions["child"].AwaitsReport);
        Assert.Null(again.Sessions["other"].AwaitsReport);
        Assert.False(StateJson.Write(again)["sessions"]!["other"]!.AsObject().ContainsKey("awaitsReport"));
    }

    [Fact]
    public void A_peer_that_asked_for_a_report_awaits_it_over_a_save()
    {
        var state = AppState.CreateDefault();
        state.Sessions["peer"] = new SessionRecord { Id = "peer", ClaudeSessionId = "p", Cwd = @"D:\p" };
        state.Sessions["worker"] = new SessionRecord { Id = "worker", ClaudeSessionId = "w", Cwd = @"D:\p", AwaitsReport = true, ReportTo = "peer" };
        state.Sessions["gone"] = new SessionRecord { Id = "gone", ClaudeSessionId = "g", Cwd = @"D:\p", AwaitsReport = true, ReportTo = "nobody" };

        var again = StateParser.Parse(StateJson.ToText(state)).State!;

        Assert.Equal("peer", again.Sessions["worker"].ReportTo);
        Assert.Equal(new[] { ("worker", "peer") }, SubthreadReports.Awaited(again).ToArray());
    }
}
