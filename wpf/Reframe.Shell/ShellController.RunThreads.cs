using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The threads new_chat tasks start, one per run: deleted once they have ended, unless the user made one theirs.</summary>
sealed partial class ShellController
{
    /// <summary>When each run's thread was last given to the deletion: one that failed (its log says why) is tried again.</summary>
    readonly Dictionary<string, DateTimeOffset> runThreadsDeleted = [];
    static readonly TimeSpan RunThreadRetry = TimeSpan.FromHours(1);

    /// <summary>Why each ended run's thread stays, as last logged: said once, not at every sweep.</summary>
    readonly Dictionary<string, string> runThreadsKept = [];

    /// <summary>The user wrote in the thread: one a scheduled run started is theirs from now on, across restarts too.</summary>
    void TakenOver(string sessionId, string why)
    {
        if (!Writable || !State.Sessions.TryGetValue(sessionId, out var record) || record.RunOf is null) return;
        TaskLog($"{sessionId}: the thread of a scheduled run stays: {why}");
        record.RunOf = null;
        Save();
    }

    /// <summary>A new_chat run's thread is deleted once it has ended (after its run, or by itself): its report went to the
    /// task's thread with message_thread, so nothing is left in it. Not one the user wrote in, renamed or is looking at,
    /// one starting, failed to start (its tile says why) or about to be resumed; messages held for it are dropped.</summary>
    void DeleteFinishedRuns()
    {
        // Behind another batch it would wait on this look at them: a later sweep looks anew.
        if (Quitting || Fixture is not null || !Writable || ChatBatchRunning) return;
        if (State.Windows.FirstOrDefault() is not { } home || windows.GetValueOrDefault(home.Id) is not { } shown) return;
        var now = DateTimeOffset.Now;
        var waiting = pendingRuns.Values.Select(r => r.Task.TargetThreadId).ToHashSet();
        var done = new List<string>();
        foreach (var record in State.Sessions.Values.Where(ScheduledTasks.IsRunThread).ToList())
        {
            var id = record.Id;
            if (Runs(id) || startsPending.Contains(id) || waiting.Contains(id) || taskActive.ContainsKey(id)
                || runThreadsDeleted.TryGetValue(id, out var tried) && now - tried < RunThreadRetry) continue;
            // Its tile was closed over what the user wrote: Exited did not see it.
            var wrote = InputGuard.UserWrote(id);
            var why = ScheduledTasks.RunThreadStays(wrote, startErrors.ContainsKey(id), Drafts.Holds(id), windows.Values.Any(w => w.IsIn(id)));
            if (why is null) done.Add(id);
            else if (wrote) TakenOver(id, why);
            else if (runThreadsKept.GetValueOrDefault(id) != why)
            {
                runThreadsKept[id] = why;
                TaskLog($"{id}: the thread of a scheduled run stays for now: {why}");
            }
        }
        if (done.Count == 0) return;
        foreach (var id in done)
        {
            runThreadsDeleted[id] = now;
            runThreadsKept.Remove(id);
            if (State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, id)) is { } window) EndSession(window.Id, id);
            if (HeldMessages.TakeFor(Held, id).Count is > 0 and var dropped)
            {
                SaveHeld();
                TaskLog($"wake: {dropped} held message(s) for the finished run thread {id} dropped");
            }
            TaskLog($"deleting {id}: its scheduled run is over");
            // A durable cron job it made (a watchdog) would outlive it and fire in the folder's other threads.
            if (State.Sessions.TryGetValue(id, out var run) && run.Launch.Provider != "gemini" && WslPaths.Parse(run.Cwd, WslShare) is null
                && File.Exists(Path.Combine(run.Cwd, ".claude", "scheduled_tasks.json")))
                RemoveOrphanCronJobs(run.Cwd, id);
        }
        shown.RetireThreads(done, "delete", confirmed: true);
    }
}
