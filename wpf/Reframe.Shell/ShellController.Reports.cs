using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A subthread's report must reach the thread that opened it. From when a thread is opened by another, or its
/// opener messages it, until it messages its opener, the opener awaits a report. If the subthread stops (idle or ended
/// after working, and still so <see cref="ReportGrace"/> later) without one, its last turn is passed to the opener:
/// a thread that answered in its own tile instead of with message_thread is not lost.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ReportGrace = TimeSpan.FromSeconds(20);

    sealed class AwaitedReport(string openerId)
    {
        public string OpenerId { get; } = openerId;
        public bool SeenBusy;
        public int Stops;
    }

    /// <summary>Subthread id → the report its opener awaits.</summary>
    readonly Dictionary<string, AwaitedReport> awaitedReports = [];

    void AwaitReport(string childId, string openerId) => awaitedReports[childId] = new AwaitedReport(openerId);

    /// <summary>The thread messaged <paramref name="targets"/>: if its opener is one of them, its report came.</summary>
    void ReportSent(string childId, IEnumerable<string> targets)
    {
        if (awaitedReports.TryGetValue(childId, out var awaited) && targets.Contains(awaited.OpenerId)) awaitedReports.Remove(childId);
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
        await Task.Delay(ReportGrace);
        // Still awaited, the same stop (not busy again since), and still stopped.
        if (!awaitedReports.TryGetValue(childId, out var now) || now != awaited || awaited.Stops != stop) return;
        if (!Stopped(Runs(childId) ? StatusOf(childId) : "ended")) return;
        awaitedReports.Remove(childId);
        if (!State.Sessions.TryGetValue(childId, out var child) || !State.Sessions.TryGetValue(awaited.OpenerId, out var opener)) return;
        var name = StateValues.SessionLabel(child.Name, child.ClaudeName, child.Cwd);
        var (_, digest) = await DigestAsync(child, 1);
        var text = $"[Reframe: the thread \"{name}\" you opened stopped without sending you a report with message_thread. "
            + $"Its last turn follows. Answer it with message_thread to \"{name}\"; read_thread shows more.]\n\n{digest}";
        var message = new HeldMessage(opener.Id, StateValues.SessionLabel(opener.Name, opener.ClaudeName, opener.Cwd), childId, name, text, DateTimeOffset.Now.ToUnixTimeMilliseconds());
        TaskLog($"report: {childId} stopped without a report; its last turn goes to {opener.Id}");
        if (Runs(opener.Id)) await AdvanceAsync(WakeRun(message, resume: false));
        else Hold(message);
    }
}
