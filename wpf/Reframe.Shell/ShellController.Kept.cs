using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The kept messages (<see cref="HeldMessages"/>) and their file, which another program can have open (#1115). Until they are read, Reframe gives
/// nothing of its own to a thread: new messages are kept in a file beside the first, which is not touched, and once all can be read they are one
/// list again and everything begins as at a start. What is kept is given only when the file without it was saved.</summary>
sealed partial class ShellController
{
    /// <summary>The files of before the start are not read yet: <see cref="Held"/> has only what came in since.</summary>
    bool heldUnread;
    /// <summary>What was dropped meanwhile, which goes for the messages in those files too (<see cref="HeldMessage.Drops"/>).</summary>
    readonly List<HeldMessage> droppedUnread = [];
    /// <summary>The last save failed: tried again at each tick, without waiting.</summary>
    bool heldUnsaved;
    /// <summary>The messages that are in a file (<see cref="HeldMessages.Key"/>).</summary>
    HashSet<string> heldOnDisk = [];
    bool startStepsDone;

    const string MeanwhileFiles = "held-*.json";
    readonly string meanwhileName = $"held-{DateTimeOffset.UtcNow.Ticks}.json";
    /// <summary>For what comes in while the files are unread; each start has its own, so that none is written over unread.</summary>
    string MeanwhileFile => Path.Combine(MessagesDir, meanwhileName);

    /// <summary>What was kept is not all known yet, or a task's run of before the start has not its place yet: nothing else is given.</summary>
    bool KeptPending => Held.Exists(m => m.Run is not null) || heldUnread;

    /// <summary>Whether something that is kept for the run's thread goes before it, and cannot be taken from the file yet.</summary>
    bool KeptBefore(PendingRun run) =>
        KeptPending || heldUnsaved && !run.Task.NewChat && Runs(run.Task.TargetThreadId) && Held.Exists(m => m.TargetId == run.Task.TargetThreadId);

    List<HeldMessage> LoadHeld()
    {
        held = [];
        heldUnread = true;
        ReadHeld(late: false);
        return held;
    }

    /// <summary>Reads the files into one list and saves that, or leaves everything as it is.</summary>
    /// <param name="late">They could not be read at the start: one attempt, without waiting.</param>
    void ReadHeld(bool late)
    {
        var patient = !late && !stopKept;
        List<HeldMessage> all;
        try
        {
            var others = Directory.Exists(MessagesDir) ? Directory.GetFiles(MessagesDir, MeanwhileFiles).Order(StringComparer.Ordinal).ToList() : [];
            all = HeldMessages.Load(HeldFile, patient);
            foreach (var file in others.Where(f => f != MeanwhileFile)) HeldMessages.Append(all, HeldMessages.Load(file, patient));
            HeldMessages.Append(all, [.. held!, .. droppedUnread]);
            // It has been told to go on since.
            all.RemoveAll(m => m is { GoesOn: true, UnsureSince: null } && pendingRuns.Values.Any(r => r.GoesOn && !r.Superseded && r.Task.TargetThreadId == m.TargetId));
            // The time in an unread file does not count toward their 14 days, nor that of a pause that ended meanwhile.
            if (late || others.Count > 0) all = all.ConvertAll(m => m with { KeptSince = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
            // What may still stand in a prompt from before the start is no message. Known before the save takes it out of the file: a file that cannot be
            // deleted ends this read, and the next one does not find it any more.
            var left = HeldMessages.TakeCleanUps(all);
            foreach (var (id, record) in left) leftBehind.TryAdd(id, record);
            // One that only looks on leaves the files to the Reframe whose they are.
            if (Writable)
            {
                if (late || others.Count > 0 || left.Count > 0) HeldMessages.Save(HeldFile, all, patient);
                // Only when they are gone is anything given: the next start would give it again. Until then the same message in two files counts once.
                foreach (var file in others) File.Delete(file);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            if (!late) TaskLog($"the kept messages cannot be read yet, and nothing is given to a thread until then: {e.Message}");
            return;
        }
        held = all;
        heldOnDisk = [.. all.Select(HeldMessages.Key)];
        (heldUnread, heldUnsaved) = (false, false);
        droppedUnread.Clear();
        if (!late) return;
        TaskLog($"the kept messages are read now: {all.Count}");
        foreach (var run in pendingRuns.Values) run.WaitingSince = DateTimeOffset.Now;
    }

    /// <summary>At the start, and at each tick: whether scheduled work, results and messages may be given. The first time they may, what the last stop left
    /// is put back, before anything is scheduled.</summary>
    internal bool ReadyToGive()
    {
        _ = Held;
        if (heldUnread) ReadHeld(late: true);
        if (heldUnsaved) SaveHeld();
        if (heldUnread || !RestoreUnsureRuns()) return false;
        if (!startStepsDone) RestoreWatchWakes();
        return startStepsDone = true;
    }

    /// <summary>Whether they are in a file now.</summary>
    /// <param name="last">At a stop: waits a moment for the file once more, though it could not be written before.</param>
    bool SaveHeld(bool last = false)
    {
        var messages = Held;
        try
        {
            HeldMessages.Save(heldUnread ? MeanwhileFile : HeldFile, heldUnread ? [.. messages, .. droppedUnread] : messages, patient: last || !heldUnsaved);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            if (!heldUnsaved) TaskLog($"held messages not saved: {e.Message}");
            heldUnsaved = true;
            return false;
        }
        if (heldUnsaved) TaskLog("held messages saved again");
        heldUnsaved = false;
        heldOnDisk = [.. messages.Select(HeldMessages.Key)];
        return true;
    }

    /// <summary>Leaves only <paramref name="rest"/> kept; false when that could not be saved: all stay kept, and nothing of them may be given.</summary>
    bool KeepOnly(List<HeldMessage> rest)
    {
        if (heldUnread) return false;
        var before = held;
        held = rest;
        if (SaveHeld()) return true;
        held = before;
        return false;
    }

    /// <summary>Drops what <paramref name="drop"/> covers, also in a file that is not read yet. Whether any was seen.</summary>
    bool DropHeld(HeldMessage drop)
    {
        var any = Held.RemoveAll(drop.Covers) > 0;
        var news = heldUnread && !droppedUnread.Exists(d => d.TargetId == drop.TargetId && d.Continues == drop.Continues && d.HeldAt >= drop.HeldAt);
        if (news) droppedUnread.Add(drop);
        if (any || news) SaveHeld();
        return any;
    }

    internal void Hold(HeldMessage message)
    {
        Held.Add(message);
        SaveHeld();
        TaskLog($"wake: held for ended {message.TargetId} from {message.AskerId}");
    }

    /// <summary>At each tick: the held messages of threads that run now (and those kept with wake, whatever their thread)
    /// become their wake-ups; those held longer than LongMessages.KeepFor are dropped, their senders told.</summary>
    internal void DeliverHeld(DateTimeOffset now)
    {
        if (Held.Count == 0) return;
        var rest = Held.ToList();
        // A paused thread's messages wait for Continue, however long: they do not expire meanwhile.
        var expired = HeldMessages.TakeExpired(rest, now, m => Paused(m.TargetId));
        var given = rest.Where(m => m.Wake || m.Continues || m.UnsureSince is not null || Runs(m.TargetId)).Select(m => m.TargetId).Distinct().ToList()
            .SelectMany(id => HeldMessages.TakeFor(rest, id)).ToList();
        if (expired.Count + given.Count == 0 || !KeepOnly(rest)) return;
        foreach (var message in expired)
        {
            TaskLog($"wake: held message for {message.TargetId} expired");
            _ = TellSenderAsync(message.AskerId, $"[Reframe: your message to \"{message.TargetName}\" was not delivered: it was kept {LongMessages.KeepFor.TotalDays:0} days and \"{message.TargetName}\" did not start.]",
                later: message.ReportOf is null && message.AskerId != message.TargetId);
        }
        var runs = new List<PendingRun>();
        foreach (var message in given)
        {
            var run = WakeRun(message, resume: message.Wake);
            TaskLog($"wake: held message delivered to {message.TargetId} ({run.Task.Id})");
            runs.Add(run);
        }
        // All in the queue first, so the first to go in takes the others with it, oldest first.
        foreach (var run in runs) _ = AdvanceAsync(run);
    }

    /// <summary>Tells the sender of a message that it was not delivered; one that has ended, at its next start.</summary>
    /// <param name="later">Whether that is so: not for a report, which Reframe wrote for it.</param>
    async Task TellSenderAsync(string? senderId, string text, bool later = true)
    {
        if (senderId is not { Length: > 0 } || Runs(senderId) && (await TypeIntoAsync(senderId, text) || stopKept)) return;
        if (!later || !State.Sessions.TryGetValue(senderId, out var sender)) return;
        var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        Hold(new HeldMessage(senderId, StateValues.SessionLabel(sender.Name, sender.ClaudeName, sender.Cwd), "", "Reframe", text, now, KeptSince: now));
    }
}
