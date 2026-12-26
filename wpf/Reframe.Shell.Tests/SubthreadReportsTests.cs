using System.IO;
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
    public void A_peers_answer_settles_its_wait_however_long_the_thread_works_on()
    {
        Assert.True(SubthreadReports.Reported(Stop.AddMinutes(-10), Stop, isPeer: true));
        Assert.False(SubthreadReports.Reported(null, Stop, isPeer: true));
    }

    [Fact]
    public void A_report_before_a_stage_reminder_is_judged_by_the_stop_it_answered()
    {
        static DateTimeOffset At(double ms) => DateTimeOffset.FromUnixTimeMilliseconds((long)ms);
        double stop = Stop.ToUnixTimeMilliseconds(), reminded = stop - 5 * 60_000, report = reminded - 5_000, note = reminded - 8 * 60_000, late = reminded + 1_000;
        Assert.True(SubthreadReports.Reported(At(report), At(SubthreadReports.DecidingStop(report, stop, reminded))));
        Assert.False(SubthreadReports.Reported(At(note), At(SubthreadReports.DecidingStop(note, stop, reminded))));
        Assert.Equal(stop, SubthreadReports.DecidingStop(late, stop, reminded));
        Assert.Equal(stop, SubthreadReports.DecidingStop(report, stop, null));
        Assert.Equal(stop, SubthreadReports.DecidingStop(null, stop, reminded));
        Assert.Equal(reminded - 1, SubthreadReports.DecidingStop(report, reminded - 1, reminded));
    }

    [Fact]
    public void The_time_of_a_stage_reminder_is_read_from_the_hosts_record()
    {
        var profile = Directory.CreateTempSubdirectory("reframe-stage-");
        try
        {
            Assert.Null(SubthreadReports.RemindedAt(profile.FullName, "t-1"));
            var file = Path.Combine(profile.CreateSubdirectory("stages").FullName, "t-1.json");
            File.WriteAllText(file, """{"issue":"example/roadmap#7","reminded_for":"x","reminded_ms":1798261616075}""");
            Assert.Equal(1798261616075, SubthreadReports.RemindedAt(profile.FullName, "t-1"));
            File.WriteAllText(file, """{"issue":"example/roadmap#7","reminded_ms":0}""");
            Assert.Null(SubthreadReports.RemindedAt(profile.FullName, "t-1"));
            File.WriteAllText(file, "{");
            Assert.Null(SubthreadReports.RemindedAt(profile.FullName, "t-1"));
        }
        finally
        {
            profile.Delete(true);
        }
    }

    [Fact]
    public void Post_report_compaction_distinguishes_closing_text_from_continued_work()
    {
        var messagedAt = Stop.AddMinutes(-7);
        // Report, compaction, one line of text, stop -> drop the wait.
        var closingText = new ChatItem[]
        {
            new UserMessageItem { Timestamp = messagedAt.AddMinutes(-5).ToString("O"), Text = "do the task" },
            new AssistantTextItem { Timestamp = messagedAt.ToString("O"), Text = "sent report" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
            new AssistantTextItem { Timestamp = Stop.ToString("O"), Text = "summary" },
        };
        Assert.Equal(PostReportCompaction.CompactionOnly, SubthreadReports.AfterReportCompaction(closingText, messagedAt));

        // Progress note, compaction, tool work, stop -> short notice without digest.
        var workedAfter = new ChatItem[]
        {
            new UserMessageItem { Timestamp = messagedAt.AddMinutes(-5).ToString("O"), Text = "do the task" },
            new AssistantTextItem { Timestamp = messagedAt.ToString("O"), Text = "progress note" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
            new ToolCallItem { Timestamp = messagedAt.AddMinutes(2).ToString("O"), Name = "Edit", Summary = "file.cs" },
            new AssistantTextItem { Timestamp = Stop.ToString("O"), Text = "done" },
        };
        Assert.Equal(PostReportCompaction.Worked, SubthreadReports.AfterReportCompaction(workedAfter, messagedAt));

        var workedInGroup = new ChatItem[]
        {
            new UserMessageItem { Timestamp = messagedAt.AddMinutes(-5).ToString("O"), Text = "do the task" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
            new ToolGroupItem { Timestamp = messagedAt.AddMinutes(2).ToString("O"), Calls = [new ToolCallItem { Name = "Read" }] },
        };
        Assert.Equal(PostReportCompaction.Worked, SubthreadReports.AfterReportCompaction(workedInGroup, messagedAt));

        // Work between two compactions, or between the message and the only one, is work too.
        var workedBetween = new ChatItem[]
        {
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
            new ToolCallItem { Timestamp = messagedAt.AddMinutes(2).ToString("O"), Name = "Edit" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(3).ToString("O") },
            new AssistantTextItem { Timestamp = Stop.ToString("O"), Text = "done" },
        };
        Assert.Equal(PostReportCompaction.Worked, SubthreadReports.AfterReportCompaction(workedBetween, messagedAt));
        Assert.Equal(PostReportCompaction.Worked, SubthreadReports.AfterReportCompaction(workedBetween[1..], messagedAt));
        // The call that sent the message is not work after it.
        var onlySent = new ChatItem[]
        {
            new ToolCallItem { Timestamp = messagedAt.AddSeconds(-1).ToString("O"), Name = "message_thread" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
        };
        Assert.Equal(PostReportCompaction.CompactionOnly, SubthreadReports.AfterReportCompaction(onlySent, messagedAt));

        // A compaction before the report does not change normal full-digest reporting.
        var beforeOnly = new ChatItem[]
        {
            new CompactionItem { Timestamp = messagedAt.AddMinutes(-2).ToString("O") },
            new AssistantTextItem { Timestamp = messagedAt.ToString("O"), Text = "progress note" },
            new AssistantTextItem { Timestamp = Stop.ToString("O"), Text = "more work" },
        };
        Assert.Equal(PostReportCompaction.None, SubthreadReports.AfterReportCompaction(beforeOnly, messagedAt));

        // A new user turn after the compaction is new work and keeps full-digest reporting.
        var newTurn = new ChatItem[]
        {
            new UserMessageItem { Timestamp = messagedAt.AddMinutes(-5).ToString("O"), Text = "do the task" },
            new CompactionItem { Timestamp = messagedAt.AddMinutes(1).ToString("O") },
            new UserMessageItem { Timestamp = messagedAt.AddMinutes(2).ToString("O"), Text = "follow-up" },
        };
        Assert.Equal(PostReportCompaction.None, SubthreadReports.AfterReportCompaction(newTurn, messagedAt));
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
    public void Every_thread_awaiting_a_report_keeps_its_wait_over_a_save()
    {
        var state = AppState.CreateDefault();
        state.Sessions["lead"] = new SessionRecord { Id = "lead", ClaudeSessionId = "l", Cwd = @"D:\p" };
        state.Sessions["peer"] = new SessionRecord { Id = "peer", ClaudeSessionId = "p", Cwd = @"D:\p" };
        state.Sessions["worker"] = new SessionRecord
        {
            Id = "worker", ClaudeSessionId = "w", Cwd = @"D:\p", OpenedBy = "lead", AwaitsReport = true,
            ReportWaits = [new ReportWait { Started = true, MessagedAt = 1234, StoppedAt = 5678 }, new ReportWait { To = "peer", ArmedAt = 99 }, new ReportWait { To = "nobody" }],
        };

        var again = StateParser.Parse(StateJson.ToText(state)).State!;

        var waits = again.Sessions["worker"].ReportWaits!;
        Assert.Equal([null, "peer", "nobody"], waits.Select(w => w.To));
        Assert.True(waits[0].Started);
        Assert.Equal(1234, waits[0].MessagedAt);
        Assert.Equal(5678, waits[0].StoppedAt);
        Assert.Null(waits[1].Started);
        Assert.Equal(99, waits[1].ArmedAt);
        // The working parent's wait follows the thread: dragged under the peer, the peer awaits it (once).
        again.Sessions["worker"].SidebarParent = "peer";
        Assert.Equal(new[] { ("worker", "peer") }, SubthreadReports.Awaited(again).Distinct().ToArray());
        again.Sessions["worker"].SidebarParent = null;
        // A thread that no longer exists awaits nothing.
        Assert.Equal(new[] { ("worker", "lead"), ("worker", "peer") }, SubthreadReports.Awaited(again).ToArray());
    }

    [Fact]
    public void An_older_states_wait_is_its_working_parents_not_worked_on_yet()
    {
        var sessions = new Dictionary<string, SessionRecord>
        {
            ["lead"] = new() { Id = "lead" },
            ["old"] = new() { Id = "old", OpenedBy = "lead", AwaitsReport = true },
            ["orphan"] = new() { Id = "orphan", OpenedBy = "gone", AwaitsReport = true },
            ["twice"] = new() { Id = "twice", OpenedBy = "lead", ReportWaits = [new ReportWait { To = "lead" }, new ReportWait { To = "lead", Started = true }, new ReportWait { To = "twice" }] },
        };

        var old = Assert.Single(SubthreadReports.Restored(sessions["old"], sessions));
        Assert.Null(old.To);
        Assert.Null(old.Started);
        Assert.Empty(SubthreadReports.Restored(sessions["orphan"], sessions));
        var twice = Assert.Single(SubthreadReports.Restored(sessions["twice"], sessions));
        Assert.True(twice.Started);
    }
}
