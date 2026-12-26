using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>What happened in the transcript after a child's last message to its parent when a compaction followed.</summary>
public enum PostReportCompaction { None, CompactionOnly, Worked }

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

    /// <summary>The stop that decides whether the message sent at <paramref name="lastMessageAt"/> was the report: when the
    /// thread wanted to stop after it but was first asked to update its stage (<paramref name="remindedAt"/>, unix ms), that
    /// one, so what it did for the stage is not reported on again.</summary>
    public static double DecidingStop(double? lastMessageAt, double stoppedAt, double? remindedAt) =>
        remindedAt is { } at && at >= lastMessageAt && at < stoppedAt ? at : stoppedAt;

    /// <summary>When the thread was last asked to update its stage (unix ms), from the note the host keeps in
    /// <paramref name="profileDir"/>; null without one.</summary>
    public static double? RemindedAt(string profileDir, string threadId)
    {
        try
        {
            var file = Path.Combine(profileDir, "stages", "reminded", threadId + ".json");
            return File.Exists(file) && (double?)JsonNode.Parse(StageBoard.ReadShared(file))?["ms"] is > 0 and var at ? at : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException or FormatException)
        {
            return null;
        }
    }

    /// <summary>Checks whether <paramref name="items"/> shows a compaction at or after <paramref name="messagedAt"/>
    /// (with no new user turn after it), and whether the thread used tools after that message, before or after a compaction.</summary>
    public static PostReportCompaction AfterReportCompaction(IReadOnlyList<ChatItem> items, DateTimeOffset messagedAt)
    {
        bool compacted = false, worked = false, seenAfter = false;
        static DateTimeOffset? At(ChatItem item) => DateTimeOffset.TryParse(item.Timestamp, System.Globalization.CultureInfo.InvariantCulture,
            System.Globalization.DateTimeStyles.None, out var parsed) ? parsed : null;
        foreach (var item in items)
        {
            var at = At(item);
            if (at >= messagedAt) seenAfter = true;
            if (item is UserMessageItem && (at is null ? seenAfter : at > messagedAt)) return PostReportCompaction.None;
            if (item is CompactionItem && (at is null ? seenAfter : at >= messagedAt)) compacted = true;
            // The call that sent the message was written before it arrived; a group is dated by its first call.
            if (item is ToolCallItem && (at is null ? seenAfter : at > messagedAt)
                || item is ToolGroupItem group && (group.Calls.Any(c => At(c) > messagedAt) || (at is null ? seenAfter : at > messagedAt))) worked = true;
        }
        return !compacted ? PostReportCompaction.None : worked ? PostReportCompaction.Worked : PostReportCompaction.CompactionOnly;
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
