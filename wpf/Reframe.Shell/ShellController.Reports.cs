using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A subthread's report must reach the thread that opened it. From when a thread is opened by another, or its
/// opener messages it, the opener awaits a report. When the subthread stops (idle or ended after working, and still so
/// <see cref="ReportGrace"/> later), a message to its opener shortly before (<see cref="SubthreadReports.Reported"/>)
/// was the report; otherwise its last turn is passed to the opener: a thread that answered in its own tile, or sent a
/// progress note and went on working, is not lost. The wait is kept in the state (SessionRecord.AwaitsReport), so a
/// reload or an update restart while the subthread works does not drop it.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ReportGrace = TimeSpan.FromSeconds(20);

    sealed class AwaitedReport(string openerId)
    {
        public string OpenerId { get; } = openerId;
        public bool SeenBusy;
        public int Stops;
        /// <summary>When it last messaged its opener, while this report is awaited.</summary>
        public DateTimeOffset? MessagedAt;
    }

    /// <summary>Subthread id → the report its opener awaits.</summary>
    readonly Dictionary<string, AwaitedReport> awaitedReports = [];

    void AwaitReport(string childId, string openerId)
    {
        awaitedReports[childId] = new AwaitedReport(openerId);
        KeepAwaited(childId, true);
    }

    void EndAwait(string childId)
    {
        awaitedReports.Remove(childId);
        KeepAwaited(childId, false);
    }

    void KeepAwaited(string childId, bool awaits)
    {
        if (!Writable || !State.Sessions.TryGetValue(childId, out var record) || (record.AwaitsReport == true) == awaits) return;
        record.AwaitsReport = awaits ? true : null;
        SaveSoon();
    }

    /// <summary>When reframe starts: the waits a previous run kept. A subthread already stopped is checked as if it had
    /// just stopped (it may have finished while reframe was away).</summary>
    void RestoreAwaitedReports()
    {
        foreach (var (childId, openerId) in SubthreadReports.Awaited(State).ToList())
        {
            if (awaitedReports.ContainsKey(childId)) continue;
            var awaited = awaitedReports[childId] = new AwaitedReport(openerId) { SeenBusy = true };
            if (Stopped(Runs(childId) ? StatusOf(childId) : "ended")) _ = PassLastTurnAsync(childId, awaited, ++awaited.Stops);
        }
    }

    /// <summary>The thread messaged <paramref name="targets"/>: if its opener is one of them, that may be its report. Sent
    /// while it is stopped, it is; sent while it works, its stop decides (<see cref="SubthreadReports.Reported"/>).</summary>
    void ReportSent(string childId, IEnumerable<string> targets)
    {
        if (!awaitedReports.TryGetValue(childId, out var awaited) || !targets.Contains(awaited.OpenerId)) return;
        if (Stopped(Runs(childId) ? StatusOf(childId) : "ended")) EndAwait(childId);
        else awaited.MessagedAt = DateTimeOffset.Now;
    }

    static bool Stopped(string status) => status is "idle" or "ended" or "error" or "done";

    void ReportStatusChanged(string sessionId)
    {
        if (!awaitedReports.TryGetValue(sessionId, out var awaited)) return;
        var status = Runs(sessionId) ? StatusOf(sessionId) : "ended";
        if (status is "busy" or "background") awaited.SeenBusy = true;
        else if (awaited.SeenBusy && Stopped(status)) _ = PassLastTurnAsync(sessionId, awaited, ++awaited.Stops);
    }

    async Task PassLastTurnAsync(string childId, AwaitedReport awaited, int stop)
    {
        var stoppedAt = DateTimeOffset.Now;
        await Task.Delay(ReportGrace);
        // Still awaited, the same stop (not busy again since), and still stopped.
        if (!awaitedReports.TryGetValue(childId, out var now) || now != awaited || awaited.Stops != stop) return;
        if (!Stopped(Runs(childId) ? StatusOf(childId) : "ended")) return;
        EndAwait(childId);
        if (SubthreadReports.Reported(awaited.MessagedAt, stoppedAt)) return;
        if (!State.Sessions.TryGetValue(childId, out var child) || !State.Sessions.TryGetValue(awaited.OpenerId, out var opener)) return;
        var name = StateValues.SessionLabel(child.Name, child.ClaudeName, child.Cwd);
        var (_, digest) = await DigestAsync(child, 1);
        var why = awaited.MessagedAt is null
            ? "stopped without sending you a report with message_thread"
            : "went on working after its last message to you and has now stopped without another";
        var text = $"[Reframe: the thread \"{name}\" you opened {why}. "
            + $"Its last turn follows. Answer it with message_thread to \"{name}\"; read_thread shows more.]\n\n{digest}";
        var message = new HeldMessage(opener.Id, StateValues.SessionLabel(opener.Name, opener.ClaudeName, opener.Cwd), childId, name, text, DateTimeOffset.Now.ToUnixTimeMilliseconds());
        TaskLog($"report: {childId} stopped without a report{(awaited.MessagedAt is null ? "" : " after its last message")}; its last turn goes to {opener.Id}");
        if (Runs(opener.Id)) await AdvanceAsync(WakeRun(message, resume: false));
        else Hold(message);
    }
}
