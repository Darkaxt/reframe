using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The kept messages (<see cref="HeldMessages"/>) and their file, which another program can have open (#1115). They are not Reframe's as long as
/// that file cannot be read, or not be replaced: from the start on, or from a save that failed. Reframe gives nothing of its own to a thread then, and
/// what it keeps goes in a file beside the first. Once the first was read and saved again, all is one list and goes on as at a start.</summary>
sealed partial class ShellController
{
    /// <summary>Since when the kept messages are not Reframe's, and the file that is in the way; null: they are. <see cref="Held"/> has then only what
    /// this Reframe knows of them.</summary>
    (DateTimeOffset Since, string File)? keptLocked;
    /// <summary>The user was told of it.</summary>
    bool toldLocked;
    /// <summary>The second file could not be written either: tried again at each tick.</summary>
    bool unsavedAside;
    /// <summary>What was dropped and may still be in a file (<see cref="HeldMessage.Drops"/>).</summary>
    readonly List<HeldMessage> dropped = [];
    /// <summary>The messages that are in a file (<see cref="HeldMessages.Key"/>).</summary>
    HashSet<string> heldOnDisk = [];
    bool startStepsDone;

    /// <summary>How long it lasts before the user is told, as nothing else would tell that everything waits.</summary>
    internal static readonly TimeSpan TellLockedAfter = TimeSpan.FromMinutes(2);

    const string MeanwhileFiles = "held-*.json";
    readonly string meanwhileName = $"held-{DateTimeOffset.UtcNow.Ticks}.json";
    /// <summary>For what is kept meanwhile; each start has its own, so that none is written over unread.</summary>
    string MeanwhileFile => Path.Combine(MessagesDir, meanwhileName);

    /// <summary>The kept messages are not Reframe's now, or a task's run of before the start has not its place yet: Reframe gives nothing, and ends or
    /// deletes no thread by itself.</summary>
    bool KeptPending => Held.Exists(m => m.Run is not null) || keptLocked is not null;

    List<HeldMessage> LoadHeld()
    {
        held = [];
        ReadHeld();
        return held;
    }

    void Locked(string file, Exception why)
    {
        if (keptLocked is null)
        {
            toldLocked = false;
            TaskLog($"the kept messages cannot be read and saved, and nothing is given to a thread until then: {Path.GetFileName(file)}: {why.Message}");
        }
        keptLocked = (keptLocked?.Since ?? DateTimeOffset.Now, file);
    }

    /// <summary>Reads the files into one list and saves that, or leaves everything as it is. While they are locked: one attempt, without waiting.</summary>
    void ReadHeld()
    {
        var late = keptLocked is not null;
        var patient = !late && !stopKept;
        var file = HeldFile;
        List<HeldMessage> all;
        try
        {
            var others = Directory.Exists(MessagesDir) ? Directory.GetFiles(MessagesDir, MeanwhileFiles).Order(StringComparer.Ordinal).ToList() : [];
            all = HeldMessages.Load(file, patient);
            foreach (var other in others.Where(f => f != MeanwhileFile)) HeldMessages.Append(all, HeldMessages.Load(file = other, patient));
            HeldMessages.Append(all, [.. held!, .. dropped]);
            // It has been told to go on since.
            all.RemoveAll(m => m is { GoesOn: true, UnsureSince: null } && pendingRuns.Values.Any(r => r.GoesOn && !r.Superseded && r.Task.TargetThreadId == m.TargetId));
            // The time in a locked file does not count toward their 14 days, nor that of a pause that ended meanwhile.
            if (late || others.Count > 0) all = all.ConvertAll(m => m with { KeptSince = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
            // What may still stand in a prompt from before the start is no message. Known before the save takes it out of the file: a file that cannot be
            // deleted ends this read, and the next one does not find it any more.
            var left = HeldMessages.TakeCleanUps(all);
            foreach (var (id, record) in left) leftBehind.TryAdd(id, record);
            // One that only looks on leaves the files to the Reframe whose they are.
            if (Writable)
            {
                file = HeldFile;
                // Also at a start without a lock: a file that can only be read shows by this. An empty list has nothing to lose.
                if (late || all.Count + others.Count + left.Count > 0) HeldMessages.Save(file, all, patient);
                // Only when they are gone is anything given: the next start would give it again. Until then the same message in two files counts once.
                foreach (var other in others) File.Delete(file = other);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Locked(file, e);
            return;
        }
        held = all;
        heldOnDisk = [.. all.Select(HeldMessages.Key)];
        keptLocked = null;
        unsavedAside = false;
        dropped.Clear();
        if (!late) return;
        TaskLog($"the kept messages are read and saved now: {all.Count}");
        foreach (var run in pendingRuns.Values)
        {
            run.WaitingSince = DateTimeOffset.Now;
            if (run.ResumedAt is not null) run.ResumedAt = DateTimeOffset.Now;
        }
    }

    /// <summary>At the start, and at each tick: whether scheduled work, results and messages may be given. The first time they may, what the last stop left
    /// is put back, before anything is scheduled.</summary>
    internal bool ReadyToGive()
    {
        _ = Held;
        if (keptLocked is not null) ReadHeld();
        if (keptLocked is not null && unsavedAside) SaveHeld();
        if (keptLocked is not null || !RestoreUnsureRuns()) return false;
        if (!startStepsDone) RestoreWatchWakes();
        return startStepsDone = true;
    }

    /// <summary>Tells the user once that everything waits, and for which file.</summary>
    void TellLocked(DateTimeOffset now)
    {
        if (toldLocked || keptLocked is not { } locked || now - locked.Since < TellLockedAfter) return;
        toldLocked = true;
        TaskLog($"the user is told that the messages wait for {Path.GetFileName(locked.File)}");
        toasts?.Show("", "Messages for your threads wait", $"Reframe cannot read and save {locked.File} since {locked.Since.LocalDateTime:HH:mm}; another program may have it open. Until then it gives your threads no messages or tasks. What you write yourself goes in.");
    }

    /// <summary>Saves the messages in the first file, whose content they are from then on; false: it is locked.</summary>
    bool SaveOwn(List<HeldMessage> messages)
    {
        try
        {
            HeldMessages.Save(HeldFile, messages);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Locked(HeldFile, e);
            return false;
        }
        heldOnDisk = [.. messages.Select(HeldMessages.Key)];
        dropped.Clear();
        return true;
    }

    /// <summary>Whether what is kept is in a file now: the first, or while that is locked the second, with what was dropped.</summary>
    bool SaveHeld()
    {
        var messages = Held;
        // Known before a stop, only the second file is waited for then.
        var patient = keptLocked is not null && stopKept;
        if (keptLocked is null && SaveOwn(messages)) return true;
        try
        {
            HeldMessages.Save(MeanwhileFile, [.. messages, .. dropped], patient);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            if (!unsavedAside) TaskLog($"held messages not saved: {e.Message}");
            unsavedAside = true;
            return false;
        }
        unsavedAside = false;
        heldOnDisk = [.. messages.Select(HeldMessages.Key)];
        return true;
    }

    /// <summary>Leaves only <paramref name="rest"/> kept; false when that could not be saved: all stay kept, and nothing of them may be given.</summary>
    bool KeepOnly(List<HeldMessage> rest)
    {
        if (keptLocked is not null || !SaveOwn(rest)) return false;
        held = rest;
        return true;
    }

    /// <summary>Drops what <paramref name="drop"/> covers, also in a file that cannot be read or replaced. Whether any was seen.</summary>
    bool DropHeld(HeldMessage drop)
    {
        var any = Held.RemoveAll(drop.Covers) > 0;
        if (!any && (keptLocked is null || dropped.Exists(d => d.TargetId == drop.TargetId && d.Continues == drop.Continues && d.HeldAt >= drop.HeldAt))) return false;
        dropped.Add(drop);
        SaveHeld();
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
