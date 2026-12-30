using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A thread's report must reach the threads that await it: its working parent (the thread it is listed under in
/// the sidebar, its opener unless the user dragged it elsewhere; resolved when the report is due, so a drag hands it on)
/// for the messages a parent sends it, and a peer that asked with message_thread's expect_report. A wait starts as the
/// message is typed in (or the thread is opened with its first prompt). When the thread then stops after working (idle
/// or ended, and still so <see cref="ReportGrace"/> later), a message to the awaiting thread shortly before
/// (<see cref="SubthreadReports.Reported"/>) was the report; otherwise its working parent is given its last turn, and a
/// peer only a notice (the thread is not its own, so none of its turns are passed on). The waits are kept in the state
/// (SessionRecord.ReportWaits, with whether it worked, when it last messaged and when it stopped), so a reload or an
/// update restart does not drop or misjudge them.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ReportGrace = TimeSpan.FromSeconds(20);

    /// <summary>Thread id → how many times it stopped: a pending check is for its latest stop only.</summary>
    readonly Dictionary<string, int> reportStops = [];

    /// <summary><paramref name="requesterId"/> (null: the thread's working parent) awaits <paramref name="childId"/>'s
    /// report from now (its message goes in).</summary>
    void AwaitReport(string childId, string? requesterId)
    {
        if (!Writable || childId == requesterId || !State.Sessions.TryGetValue(childId, out var record)) return;
        if (requesterId is null && SidebarDrop.ShownParent(record, State.Sessions) is null) return;
        var waits = record.ReportWaits ??= [];
        var wait = waits.FirstOrDefault(w => w.To == requesterId);
        if (wait is null) waits.Add(wait = new ReportWait { To = requesterId });
        // One whose thread has worked is kept as it is: its stop (perhaps being checked now) still decides, should this
        // message not be taken.
        else if (wait.Started == true) return;
        // Already working (a message queued into a busy thread may be taken in this turn): this turn's stop counts.
        wait.Started = Runs(childId) && StatusOf(childId) is "busy" or "background" ? true : null;
        wait.MessagedAt = null;
        wait.StoppedAt = null;
        SaveWaits(record);
    }

    /// <summary>A message is being typed in: its sender's wait for the thread's report starts.</summary>
    void ArmReport(PendingRun run)
    {
        if (run.Awaits is null || !State.Sessions.TryGetValue(run.Task.TargetThreadId, out var record)) return;
        var to = run.Awaits == "sender" ? run.AskerId : null;
        if (run.Awaits == "sender" && to is not { Length: > 0 }) return;
        AwaitReport(record.Id, to);
        if (record.ReportWaits?.FirstOrDefault(w => w.To == to) is not { } wait) return;
        run.PriorArmedAt = wait.ArmedAt;
        run.ArmedAt = wait.ArmedAt = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        SaveWaits(record);
    }

    /// <summary>Its message was not taken after all (the thread never took the prompt): the wait it started is let go;
    /// one the thread had worked for is left as it was before (its stop still decides as it would have).</summary>
    void DisarmReport(PendingRun run)
    {
        if (run.ArmedAt is not { } armed || !State.Sessions.TryGetValue(run.Task.TargetThreadId, out var record) || record.ReportWaits is not { } waits) return;
        // Its own wait only (the sender's, or the working parent's), undone in the reverse order of a batch's arms.
        var to = run.Awaits == "sender" ? run.AskerId : null;
        foreach (var wait in waits.Where(w => w.To == to && w.ArmedAt == armed && w.Started == true)) wait.ArmedAt = run.PriorArmedAt;
        waits.RemoveAll(w => w.To == to && w.ArmedAt == armed && w.Started != true);
        SaveWaits(record);
    }

    /// <summary>The thread works on a message written after its last reply: that reply answered an earlier one, and
    /// never counts again (whatever is armed later).</summary>
    static void VoidOlderReply(ReportWait wait)
    {
        if (wait.ArmedAt > wait.MessagedAt) wait.MessagedAt = null;
    }

    /// <summary>A report passed on (<see cref="HeldMessage.ReportOf"/>) whose thread was moved under another thread or to
    /// the top level since: not given to its former parent.</summary>
    bool StaleReport(PendingRun run) =>
        run.ReportOf is { } childId && (!State.Sessions.TryGetValue(childId, out var child) || SidebarDrop.ShownParent(child, State.Sessions) != run.Task.TargetThreadId);

    /// <summary>Drops the stale reports waiting for <paramref name="run"/>'s thread; true when that was one of them.</summary>
    bool DropStaleReports(PendingRun run)
    {
        foreach (var stale in pendingRuns.Values.Where(r => r.Task.TargetThreadId == run.Task.TargetThreadId && (r == run || !r.Busy) && StaleReport(r)).ToList())
        {
            pendingRuns.Remove(stale.Task.Id);
            TaskLog($"{stale.Task.Id}: dropped: {stale.ReportOf} is no longer listed under {run.Task.TargetThreadId}");
        }
        return !pendingRuns.ContainsKey(run.Task.Id);
    }

    /// <summary>A batch not written after all: the files its long messages were put in are not left in the inbox (they
    /// are written again when it goes in).</summary>
    static void DiscardUnsent(IEnumerable<string?> files)
    {
        foreach (var file in files.OfType<string>())
        {
            try
            {
                File.Delete(file);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        }
    }

    /// <summary>A report held by an older version (its last turn passed on, without <see cref="HeldMessage.ReportOf"/>):
    /// the thread it came from, so it is still checked against the thread's working parent.</summary>
    static string? LegacyReportOf(HeldMessage message) =>
        message.AskerId is { Length: > 0 } && message.Text.StartsWith("[Reframe: the thread \"", StringComparison.Ordinal)
            && message.Text.Contains("Its last turn follows.", StringComparison.Ordinal) ? message.AskerId : null;

    void SaveWaits(SessionRecord record)
    {
        if (record.ReportWaits is { Count: 0 }) record.ReportWaits = null;
        record.AwaitsReport = record.ReportWaits is not null ? true : null;
        SaveSoon();
    }

    /// <summary>When reframe starts: the waits a previous run kept (an older version's too). A message written before
    /// the stop counts as worked on when the thread works now, or its transcript was written since. A thread already
    /// stopped after working is judged at once, on the stop it was seen to make (it may have finished while reframe was
    /// away; a resumed Gemini thread's starting turn comes later and is not its work).</summary>
    void RestoreAwaitedReports()
    {
        foreach (var record in State.Sessions.Values.ToList())
        {
            var restored = SubthreadReports.Restored(record, State.Sessions);
            if (restored.Count == 0 && record.ReportWaits is null && record.AwaitsReport is null) continue;
            var status = Runs(record.Id) ? StatusOf(record.Id) : "ended";
            // Armed and not judged by a stop since: was its message worked on?
            if (restored.Any(w => w.ArmedAt > (w.StoppedAt ?? 0) && w.Started != true || w.Started == true && w.StoppedAt < w.ArmedAt))
            {
                var written = TranscriptOf(record) is { } file && File.Exists(file) ? new DateTimeOffset(File.GetLastWriteTimeUtc(file)).ToUnixTimeMilliseconds() : 0;
                foreach (var wait in restored.Where(w => w.ArmedAt is { } armed && (status is "busy" or "background" || written > armed)))
                {
                    // A follow-up written after the stop it had: its work (since) is what is judged now.
                    if (wait.Started == true && wait.StoppedAt < wait.ArmedAt) wait.StoppedAt = null;
                    wait.Started ??= true;
                    VoidOlderReply(wait);
                }
                // No sign it was taken, and a new process will start for it: let go now, before its own turns (a
                // Gemini thread's starting turn) could pass for it. A client that survived the reload keeps it.
                if (!Runs(record.Id)) restored.RemoveAll(w => w.Started != true && w.ArmedAt is not null);
            }
            record.ReportWaits = restored;
            SaveWaits(record);
            if (restored.Any(w => w.Started == true) && Stopped(status)) _ = PassLastTurnAsync(record.Id, Stop(record.Id), restored: true);
        }
    }

    int Stop(string childId) => reportStops[childId] = reportStops.GetValueOrDefault(childId) + 1;

    /// <summary>The thread messaged <paramref name="targets"/>: to a thread awaiting its report, that may be the report.
    /// Sent while it is stopped, or to a peer (<see cref="ReportWait.To"/>), it settles the wait at once; sent to its
    /// working parent while it still works, its stop decides (<see cref="SubthreadReports.Reported"/>).</summary>
    void ReportSent(string childId, IEnumerable<string> targets)
    {
        if (!Writable || !State.Sessions.TryGetValue(childId, out var record) || record.ReportWaits is not { } waits) return;
        var to = targets.ToHashSet();
        var parent = SidebarDrop.ShownParent(record, State.Sessions);
        bool For(ReportWait w) => (w.To ?? parent) is { } awaiting && to.Contains(awaiting);
        if (!waits.Any(For)) return;
        if (Stopped(Runs(childId) ? StatusOf(childId) : "ended")) waits.RemoveAll(For);
        else
        {
            waits.RemoveAll(w => w.To is not null && For(w));
            foreach (var wait in waits.Where(For)) wait.MessagedAt = DateTimeOffset.Now.ToUnixTimeMilliseconds();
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
            if (waits.Any(w => w.Started != true || w.StoppedAt is not null || w.ArmedAt > w.MessagedAt))
            {
                foreach (var wait in waits)
                {
                    wait.Started = true;
                    wait.StoppedAt = null;
                    VoidOlderReply(wait);
                }
                SaveWaits(record);
            }
        }
        else if (Stopped(status) && waits.Any(w => w.Started == true))
        {
            var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
            foreach (var wait in waits.Where(w => w.Started == true && w.StoppedAt is null))
            {
                // Its first stop since: a message taken while it was busy (no busy event) voids the reply before it.
                wait.StoppedAt = now;
                VoidOlderReply(wait);
            }
            SaveWaits(record);
            _ = PassLastTurnAsync(sessionId, Stop(sessionId), restored: false);
        }
    }

    internal async Task PassLastTurnAsync(string childId, int stop, bool restored)
    {
        if (!restored)
        {
            await Task.Delay(ReportGrace);
            // The same stop (not busy again since), and still stopped.
            if (reportStops.GetValueOrDefault(childId) != stop || !Stopped(Runs(childId) ? StatusOf(childId) : "ended")) return;
        }
        if (!State.Sessions.TryGetValue(childId, out var child) || child.ReportWaits is not { } waits) return;
        // Refused for its limit: not done. It goes on after the reset, and that work's stop decides.
        if (GoesOnLater(childId)) return;
        // It waits for a run, a job or its own next look, and goes on by itself (ShellController.Waits): the stop after that decides.
        if (WaitOf(childId) is not null) return;
        var now = DateTimeOffset.Now;
        var due = waits.Where(w => w.Started == true).ToList();
        if (due.Count == 0) return;
        waits.RemoveAll(due.Contains);
        // A message written after this stop (its Enter may still be coming): this settles the stop only, and its own wait
        // goes on (not for a thread that runs no more since the restart: nothing of it was taken).
        foreach (var wait in due.Where(w => w.ArmedAt > (w.StoppedAt ?? now.ToUnixTimeMilliseconds())))
            if (!restored || Runs(childId))
                waits.Add(new ReportWait { To = wait.To, ArmedAt = wait.ArmedAt, Started = Runs(childId) && StatusOf(childId) is "busy" or "background" ? true : null });
        SaveWaits(child);
        // One that ended in an error did not finish, whatever it wrote before.
        var failed = TurnFailureOf(childId);
        // Those that got no report: a message to them shortly before the stop was one (or any answer for a peer),
        // unless a newer message was written in between (its work is what the stop ends).
        var reminded = SubthreadReports.RemindedAt(App.ProfileDir, childId);
        due.RemoveAll(w => failed is null && SubthreadReports.Reported(w.MessagedAt is { } ms ? DateTimeOffset.FromUnixTimeMilliseconds((long)ms) : null,
            DateTimeOffset.FromUnixTimeMilliseconds((long)SubthreadReports.DecidingStop(w.MessagedAt, w.StoppedAt ?? now.ToUnixTimeMilliseconds(), reminded)), isPeer: w.To is not null)
            && !(w.ArmedAt > w.MessagedAt && w.ArmedAt < (w.StoppedAt ?? now.ToUnixTimeMilliseconds())));
        if (due.Count == 0) return;
        var name = StateValues.SessionLabel(child.Name, child.ClaudeName, child.Cwd);
        // Read before deciding who is told (read now, before a resumed thread's starting turn writes to it).
        var parent = SidebarDrop.ShownParent(child, State.Sessions);
        var needsTranscript = due.Any(w => w.To is null || w.To == parent);
        IReadOnlyList<ChatItem>? items = null;
        var unreadable = false;
        try
        {
            if (needsTranscript) items = await TranscriptItemsAsync(child);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // The waits are settled already: they are told without the turn.
            unreadable = true;
            TaskLog($"report: the transcript of {childId} could not be read: {e.Message}");
        }
        var compactionByWait = new Dictionary<ReportWait, PostReportCompaction>();
        if (items is not null && failed is null)
        {
            foreach (var w in due)
            {
                if (w.MessagedAt is { } ms && !(w.ArmedAt > w.MessagedAt && w.ArmedAt < (w.StoppedAt ?? now.ToUnixTimeMilliseconds())))
                    compactionByWait[w] = SubthreadReports.AfterReportCompaction(items, DateTimeOffset.FromUnixTimeMilliseconds((long)ms));
            }
            due.RemoveAll(w => compactionByWait.GetValueOrDefault(w) == PostReportCompaction.CompactionOnly);
        }
        if (due.Count == 0) return;
        var needsDigest = due.Any(w => (w.To is null || w.To == parent) && compactionByWait.GetValueOrDefault(w) == PostReportCompaction.None);
        var digest = !needsDigest ? null
            : unreadable ? "Its transcript could not be read just now; read_thread shows it later."
            : items is null ? "Its transcript was not found (it may not have started yet)."
            : ThreadDigest.Render(items, 1) is { Length: > 0 } rendered ? rendered : "(nothing said yet)";
        // Who is told: the working parent as it is now (the user may have dragged the thread meanwhile), each once.
        parent = SidebarDrop.ShownParent(child, State.Sessions);
        var told = new HashSet<string>();
        foreach (var wait in due.OrderBy(w => w.To is null ? 0 : 1))
        {
            if ((wait.To ?? parent) is not { } to || !told.Add(to) || !State.Sessions.TryGetValue(to, out var asker)) continue;
            string text;
            var compaction = compactionByWait.GetValueOrDefault(wait);
            var isParent = to == parent && (compaction == PostReportCompaction.Worked || digest is not null);
            if (failed is not null)
            {
                var whose = child.OpenedBy == to ? "you opened" : "listed under you";
                if (ClaimFailureNotice(child, to, failed.Text, to == parent, digest,
                    () => to == parent ? failed.Report(name, whose, child.Launch.Provider, digest) : failed.Answer(name, child.Launch.Provider)) is not { } notice) continue;
                text = notice;
                TaskLog($"report: {childId} stopped on an error; told to {to}");
            }
            else if (isParent && compaction == PostReportCompaction.Worked)
            {
                var whose = child.OpenedBy == to ? "you opened" : "listed under you";
                text = $"[Reframe: the thread \"{name}\" {whose}{PauseNote(childId)} worked on after its last message to you, was compacted on the way and has now stopped. "
                    + $"That message may have been its report; read_thread shows the rest. Answer it with message_thread to \"{name}\".]";
                TaskLog($"report: {childId} worked on after its last message and was compacted; short notice goes to {to}");
            }
            else if (isParent)
            {
                var why = wait.MessagedAt is null
                    ? "stopped without sending you a report with message_thread"
                    : "went on working after its last message to you and has now stopped without another";
                var whose = child.OpenedBy == to ? "you opened" : "listed under you";
                text = $"[Reframe: the thread \"{name}\" {whose}{PauseNote(childId)} {why}. "
                    + $"Its last turn follows. Answer it with message_thread to \"{name}\"; read_thread shows more.]\n\n{digest}";
                TaskLog($"report: {childId} stopped without a report{(wait.MessagedAt is null ? "" : " after its last message")}; its last turn goes to {to}");
            }
            else
            {
                // A peer that asked for a report (expect_report) is told only that none came (read_thread shows more).
                text = $"[Reframe: the thread \"{name}\"{PauseNote(childId)} stopped after your message without answering you with message_thread. "
                    + "Ask it again with message_thread, or see what it did with read_thread.]";
                TaskLog($"report: {childId} stopped without answering {to}, which asked for a report");
            }
            var message = new HeldMessage(asker.Id, StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd), childId, name, text,
                DateTimeOffset.Now.ToUnixTimeMilliseconds(), ReportOf: isParent ? childId : null);
            if (Runs(asker.Id)) await AdvanceAsync(WakeRun(message, resume: false));
            else Hold(message);
        }
    }
}
