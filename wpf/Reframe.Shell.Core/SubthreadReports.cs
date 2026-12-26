namespace Reframe.Shell.Core;

/// <summary>When a subthread's work counts as reported to the thread that opened it (see ShellController.Reports).</summary>
public static class SubthreadReports
{
    /// <summary>A message to the opener this long before the subthread stopped was its report; one sent earlier was a
    /// progress note or a question, and the turn that went on after it is passed to the opener.</summary>
    public static readonly TimeSpan FinalWindow = TimeSpan.FromMinutes(2);

    /// <summary>The subthread stopped at <paramref name="stoppedAt"/>: did its last message to its opener report it?
    /// A peer (<paramref name="isPeer"/>) asked for an answer, so any message after the request settles its wait; the
    /// <see cref="FinalWindow"/> rule is for a working parent, whose child's early message may be only a progress note.</summary>
    public static bool Reported(DateTimeOffset? lastMessageAt, DateTimeOffset stoppedAt, bool isPeer = false) =>
        lastMessageAt is { } at && (isPeer || stoppedAt - at <= FinalWindow);

    /// <summary>True when <paramref name="items"/> shows a compaction at or after <paramref name="messagedAt"/> and no
    /// new user turn after it: a compaction alone after the report was delivered is not a new work turn.</summary>
    public static bool CompactedAfterReport(IReadOnlyList<ChatItem> items, DateTimeOffset messagedAt)
    {
        var compacted = false;
        var seenAfter = false;
        foreach (var item in items)
        {
            var at = DateTimeOffset.TryParse(item.Timestamp, System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.None, out var parsed)
                ? parsed : (DateTimeOffset?)null;
            if (at >= messagedAt) seenAfter = true;
            if (item is UserMessageItem && (at is null ? seenAfter : at > messagedAt)) return false;
            if (item is CompactionItem && (at is null ? seenAfter : at >= messagedAt)) compacted = true;
        }
        return compacted;
    }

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
