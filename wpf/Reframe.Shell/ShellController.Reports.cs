using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A thread's report must reach the threads that await it: its working parent (the thread it is listed under in
/// the sidebar, its opener unless the user dragged it elsewhere) for the messages that parent sends it, and a peer that
/// asked with message_thread's expect_report. A wait starts once the message is typed in (or the thread is opened with
/// its first prompt). When the thread then stops after working (idle or ended, and still so <see cref="ReportGrace"/>
/// later), a message to the awaiting thread shortly before (<see cref="SubthreadReports.Reported"/>) was the report;
/// otherwise its working parent is given its last turn, and a peer only a notice (the thread is not its own, so none of
/// its turns are passed on). The waits are kept in the state (SessionRecord.ReportWaits, with whether it worked and when
/// it last messaged), so a reload or an update restart does not drop or misjudge them.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ReportGrace = TimeSpan.FromSeconds(20);

    /// <summary>Thread id → how many times it stopped: a pending check is for its latest stop only.</summary>
    readonly Dictionary<string, int> reportStops = [];

    /// <summary><paramref name="requesterId"/> awaits <paramref name="childId"/>'s report from now (its message is in).</summary>
    void AwaitReport(string childId, string requesterId)
    {
        if (!Writable || childId == requesterId || !State.Sessions.TryGetValue(childId, out var record)) return;
        var waits = record.ReportWaits ??= [];
        var wait = waits.FirstOrDefault(w => w.To == requesterId);
        if (wait is null) waits.Add(wait = new ReportWait { To = requesterId });
        // Already working (a message queued into a busy thread may be taken in this turn): this turn's stop counts.
        wait.Started = Runs(childId) && StatusOf(childId) is "busy" or "background" ? true : null;
        wait.MessagedAt = null;
        SaveWaits(record);
    }

    void SaveWaits(SessionRecord record)
    {
        if (record.ReportWaits is { Count: 0 }) record.ReportWaits = null;
        record.AwaitsReport = record.ReportWaits is not null ? true : null;
        SaveSoon();
    }

    /// <summary>When reframe starts: the waits a previous run kept (an older version's too). A thread already stopped
    /// after working is checked as if it had just stopped (it may have finished while reframe was away).</summary>
    void RestoreAwaitedReports()
    {
        foreach (var record in State.Sessions.Values.ToList())
        {
            var restored = SubthreadReports.Restored(record, State.Sessions);
            if (restored.Count == 0 && record.ReportWaits is null && record.AwaitsReport is null) continue;
            record.ReportWaits = restored;
            SaveWaits(record);
            if (restored.Any(w => w.Started == true) && Stopped(Runs(record.Id) ? StatusOf(record.Id) : "ended"))
                _ = PassLastTurnAsync(record.Id, Stop(record.Id));
        }
    }

    int Stop(string childId) => reportStops[childId] = reportStops.GetValueOrDefault(childId) + 1;

    /// <summary>The thread messaged <paramref name="targets"/>: to a thread awaiting its report, that may be the report.
    /// Sent while it is stopped, it is; sent while it works, its stop decides (<see cref="SubthreadReports.Reported"/>).</summary>
    void ReportSent(string childId, IEnumerable<string> targets)
    {
        if (!Writable || !State.Sessions.TryGetValue(childId, out var record) || record.ReportWaits is not { } waits) return;
        var to = targets.ToHashSet();
        if (!waits.Any(w => to.Contains(w.To))) return;
        if (Stopped(Runs(childId) ? StatusOf(childId) : "ended")) waits.RemoveAll(w => to.Contains(w.To));
        else foreach (var wait in waits.Where(w => to.Contains(w.To))) wait.MessagedAt = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        SaveWaits(record);
    }

    /// <summary>The user dragged the thread under another (or to the top level): the waits of its former working parent
    /// go to the new one (none at the top level).</summary>
    void ReportParentChanged(SessionRecord record, string? before, string? after)
    {
        if (!Writable || before == after || before is null || record.ReportWaits is not { } waits) return;
        foreach (var wait in waits.Where(w => w.To == before).ToList())
        {
            if (after is null || waits.Any(w => w.To == after)) waits.Remove(wait);
            else wait.To = after;
        }
        SaveWaits(record);
    }

    static bool Stopped(string status) => status is "idle" or "ended" or "error" or "done";

    /// <summary>A Gemini thread's starting turn (before its first prompt or Reframe's messages go in): not its work.</summary>
    bool InStartingTurn(string sessionId) => firstPrompts.TryGetValue(sessionId, out var waiting) && !waiting.Giving;

    void ReportStatusChanged(string sessionId)
    {
        if (!Writable || !State.Sessions.TryGetValue(sessionId, out var record) || record.ReportWaits is not { Count: > 0 } waits || InStartingTurn(sessionId)) return;
        var status = Runs(sessionId) ? StatusOf(sessionId) : "ended";
        if (status is "busy" or "background")
        {
            if (waits.Any(w => w.Started != true))
            {
                foreach (var wait in waits) wait.Started = true;
                SaveWaits(record);
            }
        }
        else if (Stopped(status) && waits.Any(w => w.Started == true)) _ = PassLastTurnAsync(sessionId, Stop(sessionId));
    }

    async Task PassLastTurnAsync(string childId, int stop)
    {
        var stoppedAt = DateTimeOffset.Now;
        await Task.Delay(ReportGrace);
        // The same stop (not busy again since), and still stopped.
        if (reportStops.GetValueOrDefault(childId) != stop || !Stopped(Runs(childId) ? StatusOf(childId) : "ended")) return;
        if (!State.Sessions.TryGetValue(childId, out var child) || child.ReportWaits is not { } waits) return;
        var due = waits.Where(w => w.Started == true).ToList();
        if (due.Count == 0) return;
        waits.RemoveAll(due.Contains);
        SaveWaits(child);
        var name = StateValues.SessionLabel(child.Name, child.ClaudeName, child.Cwd);
        var parent = SidebarDrop.ShownParent(child, State.Sessions);
        string? digest = null;
        foreach (var wait in due)
        {
            var messagedAt = wait.MessagedAt is { } ms ? DateTimeOffset.FromUnixTimeMilliseconds((long)ms) : (DateTimeOffset?)null;
            if (SubthreadReports.Reported(messagedAt, stoppedAt) || !State.Sessions.TryGetValue(wait.To, out var asker)) continue;
            string text;
            if (wait.To == parent)
            {
                digest ??= (await DigestAsync(child, 1)).Item2;
                var why = messagedAt is null
                    ? "stopped without sending you a report with message_thread"
                    : "went on working after its last message to you and has now stopped without another";
                var whose = child.OpenedBy == wait.To ? "you opened" : "listed under you";
                text = $"[Reframe: the thread \"{name}\" {whose} {why}. "
                    + $"Its last turn follows. Answer it with message_thread to \"{name}\"; read_thread shows more.]\n\n{digest}";
                TaskLog($"report: {childId} stopped without a report{(messagedAt is null ? "" : " after its last message")}; its last turn goes to {wait.To}");
            }
            else
            {
                // A peer that asked for a report (expect_report) is told only that none came (read_thread shows more).
                text = $"[Reframe: the thread \"{name}\" stopped after your message without answering you with message_thread. "
                    + "Ask it again with message_thread, or see what it did with read_thread.]";
                TaskLog($"report: {childId} stopped without answering {wait.To}, which asked for a report");
            }
            var message = new HeldMessage(asker.Id, StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd), childId, name, text, DateTimeOffset.Now.ToUnixTimeMilliseconds());
            if (Runs(asker.Id)) await AdvanceAsync(WakeRun(message, resume: false));
            else Hold(message);
        }
    }
}
