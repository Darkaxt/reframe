using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What waits, or is on its way, as Reframe stops (an update's restart, Reload, Quit): all of it is only in memory, and is kept once for the
/// next start.</summary>
sealed partial class ShellController
{
    /// <summary>What waits was kept: no Enter follows any more, so that what is kept as without one has got none (#1024).</summary>
    bool stopKept;

    /// <summary>Whatever waits for its thread, each by its one owner: the queue's runs (<see cref="PendingRun.AtStop"/>), what is typed in directly
    /// (<see cref="DirectSends"/>), and the first prompts whose turn has not come. The chat keeps its own (<see cref="ChatDrafts"/>).</summary>
    internal void KeepPendingMessages()
    {
        stopKept = true;
        var (kept, before) = (0, Held.Count);
        var briefs = new List<SessionRecord>();
        KeepCarriedWakeups();
        foreach (var run in pendingRuns.Values.ToList())
            if (KeepSafely(run)) kept++;
        foreach (var message in directSends.Stop(AsKept))
        {
            Held.Add(turnErrors.Keep(message, DateTimeOffset.Now));
            kept++;
        }
        // One being typed in is a direct send.
        foreach (var (id, waiting) in firstPrompts.Where(f => !f.Value.Giving).ToList())
        {
            if (!State.Sessions.TryGetValue(id, out var record)) continue;
            firstPrompts.Remove(id);
            // Opened without a prompt: nothing to keep (the next start resumes it, with its tools at its first turn).
            if (waiting.Text is null) continue;
            var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
            Held.Add(new HeldMessage(id, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), "", "Reframe", waiting.Text, now, KeptSince: now));
            briefs.Add(record);
            TaskLog($"first prompt: {id} has not had its first prompt yet; kept for the next start");
            kept++;
        }
        // Not messages: what is taken out before the next text, by its record.
        foreach (var (id, left) in leftBehind)
            if (AsKept(id, left) is { Own: true } own)
            {
                Held.Add(HeldMessages.CleanUpOf(id, own, DateTimeOffset.Now));
                kept++;
            }
        leftBehind.Clear();
        // Also what could not be saved when it came in; the rest stays with its task.
        var unsaved = Held.Count(m => !heldOnDisk.Contains(HeldMessages.Key(m)));
        var elsewhere = kept - (Held.Count - before);
        // The next start sees by its file that this one has not read the first.
        if (kept + unsaved == 0 && !heldUnsaved && !heldUnread) return;
        if (!SaveHeld(last: true))
        {
            TaskLog($"wake: {elsewhere} undelivered message(s) and run(s) kept for the next start, {unsaved} not kept: their file could not be written");
            return;
        }
        foreach (var record in briefs) GaveFirstPrompt(record);
        if (elsewhere + unsaved > 0) TaskLog($"wake: {elsewhere + unsaved} undelivered message(s) and run(s) kept for the next start");
    }

    void KeepCarriedWakeups()
    {
        try
        {
            CarriedWakeups.Save(CarriedFile, carriedWakeups);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"the wake-ups of threads whose client was started anew were not kept: {e.Message}");
        }
    }

    /// <summary>A run as the shell stops: a message is held (with its first time), also one that is looked for; the items of a watch's wake, which were
    /// already saved as seen, stay with their watch; a scheduled run is given back (the task's runs as they were before it was taken), so it is due
    /// again at the next start. One whose thread is on its way is given, and stays accounted (#1013). Whether something was kept.</summary>
    bool KeepForNextStart(PendingRun run)
    {
        var target = run.Task.TargetThreadId;
        // Nothing is written back to another task that has its id by now.
        if (Obsolete(run) || run.Wake is null && ScheduledTasks.Read(TasksDir, run.Task.Id) is { } now && now.CreatedAt != run.Task.CreatedAt)
        {
            DropRun(run.Task.Id);
            return false;
        }
        var next = run.AtStop;
        if (next is PendingRun.Stop.Given or PendingRun.Stop.LookedFor && run.Later is { } later) KeepItems(run.Task, later);
        switch (next)
        {
            case PendingRun.Stop.Given:
                if (run.Committed) Finish(run, true, ChildHandoff.Stopped);
                return false;
            // Whatever it is, it was typed in: only looked for, as the run it is.
            case PendingRun.Stop.LookedFor:
                run.Unsure = AsKept(target, run.Unsure);
                goto case PendingRun.Stop.Message;
            // A Continue stays one: its thread stays paused, and it goes in first at the next start.
            case PendingRun.Stop.Message:
                Held.Add(turnErrors.Keep(run.Keep(DateTimeOffset.Now), DateTimeOffset.Now));
                break;
            // Given again at the next start, as the watch's own run.
            case PendingRun.Stop.Items:
                KeepItems(run.Task, run.Later is { } more ? Watches.Merge(run.WatchItems!, more) : run.WatchItems!);
                break;
            case PendingRun.Stop.DueAgain:
                ScheduledTasks.WriteRuns(TasksDir, run.Task.Id, run.Before!);
                break;
        }
        pendingRuns.Remove(run.Task.Id);
        return true;
    }

    /// <summary>Keeps a watch's items with it, behind any kept earlier and not claimed yet (merged, the later line winning). A wait's
    /// result is kept for the wait as it was set up then (<see cref="WaitKey"/>).</summary>
    static void KeepItems(ScheduledTask task, List<string> items)
    {
        var state = Watches.ReadState(TasksDir, task.Id) ?? new WatchState(Watches.CommandKey(task), new Dictionary<string, string>(), 0);
        long? revision = task.IsWait ? task.UpdatedAt : null;
        Watches.WriteState(TasksDir, task.Id, state with { Pending = Watches.Merge(state.PendingFor == revision ? state.Pending ?? [] : [], items), PendingFor = revision });
    }

    /// <summary><see cref="KeepForNextStart"/>; a file that cannot be written leaves the run as it is and the stop goes on.</summary>
    bool KeepSafely(PendingRun run)
    {
        try
        {
            return KeepForNextStart(run);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{run.Task.Id}: not kept for the next start: {e.Message}");
            return false;
        }
    }
}
