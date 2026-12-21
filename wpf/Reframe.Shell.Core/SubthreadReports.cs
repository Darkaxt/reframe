namespace Reframe.Shell.Core;

/// <summary>When a subthread's work counts as reported to the thread that opened it (see ShellController.Reports).</summary>
public static class SubthreadReports
{
    /// <summary>A message to the opener this long before the subthread stopped was its report; one sent earlier was a
    /// progress note or a question, and the turn that went on after it is passed to the opener.</summary>
    public static readonly TimeSpan FinalWindow = TimeSpan.FromMinutes(2);

    /// <summary>The subthread stopped at <paramref name="stoppedAt"/>: did its last message to its opener report it?</summary>
    public static bool Reported(DateTimeOffset? lastMessageAt, DateTimeOffset stoppedAt) =>
        lastMessageAt is { } at && stoppedAt - at <= FinalWindow;

    /// <summary>A thread's report waits as restored when reframe starts: its <see cref="SessionRecord.ReportWaits"/>, or for
    /// a state written by an older version (<see cref="SessionRecord.AwaitsReport"/> alone) its working parent's, not
    /// worked on yet: an older version never restored them, so what it kept may be long done or still held, and only the
    /// thread's next work decides. Waits of threads that no longer exist are dropped.</summary>
    public static List<ReportWait> Restored(SessionRecord record, IReadOnlyDictionary<string, SessionRecord> sessions)
    {
        var waits = record.ReportWaits ?? (record.AwaitsReport == true ? [new ReportWait()] : []);
        return [.. waits.Where(w => w.To is null ? SidebarDrop.ShownParent(record, sessions) is not null : w.To != record.Id && sessions.ContainsKey(w.To)).GroupBy(w => w.To ?? "").Select(g => g.Last())];
    }

    /// <summary>Every awaited report as (thread id, awaiting thread id), as restored, the working parent resolved.</summary>
    public static IEnumerable<(string ChildId, string OpenerId)> Awaited(AppState state) =>
        state.Sessions.Values.SelectMany(r => Restored(r, state.Sessions)
            .Select(w => w.To ?? SidebarDrop.ShownParent(r, state.Sessions)).OfType<string>().Select(to => (r.Id, to)));
}
