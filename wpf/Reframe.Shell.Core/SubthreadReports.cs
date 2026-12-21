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

    /// <summary>The threads whose openers (or the peer named by <see cref="SessionRecord.ReportTo"/>) still await a report
    /// (<see cref="SessionRecord.AwaitsReport"/>), restored when reframe starts: thread id → awaiting thread id. One that
    /// no longer exists awaits nothing.</summary>
    public static IEnumerable<(string ChildId, string OpenerId)> Awaited(AppState state) =>
        state.Sessions.Values
            .Where(r => r.AwaitsReport == true && (r.ReportTo ?? r.OpenedBy) is { Length: > 0 } opener && state.Sessions.ContainsKey(opener))
            .Select(r => (r.Id, (r.ReportTo ?? r.OpenedBy)!));
}
