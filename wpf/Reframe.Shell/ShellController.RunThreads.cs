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

    /// <summary>It runs, starts, waits for work that resumes it, or is about to be resumed for a message.</summary>
    bool AtWork(string id) => Runs(id) || startsPending.Contains(id) || taskActive.ContainsKey(id) || WaitOf(id) is not null || pendingRuns.Values.Any(r => r.Task.TargetThreadId == id);

    /// <summary>Why a run's thread that has ended stays, for now or for good; null when it can go. Asked again just before it is
    /// deleted: whatever the user did meanwhile counts.</summary>
    string? RunThreadStays(string id) =>
        !State.Sessions.TryGetValue(id, out var record) || !ScheduledTasks.IsRunThread(record, tasks) ? "it is no longer a scheduled run's"
        : Quitting ? "Reframe is stopping"
        : AtWork(id) ? "it is at work"
        : ScheduledTasks.RunThreadStays(InputGuard.UserWrote(id), startErrors.ContainsKey(id), Drafts.Holds(id), windows.Values.Any(w => w.IsIn(id)));

    /// <summary>A new_chat run's thread is deleted once it has ended (after its run, or by itself): its report went to the
    /// task's thread with message_thread, so nothing is left in it. Not one the user wrote in, renamed or is looking at,
    /// one starting, failed to start (its tile says why) or about to be resumed; messages held for it are dropped.</summary>
    void DeleteFinishedRuns()
    {
        // Behind another batch it would wait on this look at them: a later sweep looks anew.
        if (Quitting || Fixture is not null || !Writable || ChatBatchRunning) return;
        if (State.Windows.FirstOrDefault() is not { } home || windows.GetValueOrDefault(home.Id) is not { } shown) return;
        ShowUndeleted();
        var now = DateTimeOffset.Now;
        var done = new List<string>();
        foreach (var record in State.Sessions.Values.Where(r => ScheduledTasks.IsRunThread(r, tasks)).ToList())
        {
            var id = record.Id;
            if (AtWork(id) || runThreadsDeleted.TryGetValue(id, out var tried) && now - tried < RunThreadRetry) continue;
            var why = RunThreadStays(id);
            if (why is null) done.Add(id);
            // Its tile was closed over what the user wrote: Exited did not see it.
            else if (InputGuard.UserWrote(id)) TakenOver(id, why);
            else if (runThreadsKept.GetValueOrDefault(id) != why)
            {
                runThreadsKept[id] = why;
                TaskLog($"{id}: the thread of a scheduled run stays for now: {why}");
            }
        }
        if (done.Count > 0) _ = DeleteRunThreadsAsync(shown, done);
    }

    async Task DeleteRunThreadsAsync(MainWindow shown, List<string> done)
    {
        var folders = new Dictionary<string, string>();
        foreach (var id in done)
        {
            runThreadsDeleted[id] = DateTimeOffset.Now;
            runThreadsKept.Remove(id);
            if (State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, id)) is { } window) EndSession(window.Id, id, endedBy: "reframe");
            TaskLog($"deleting {id}: its scheduled run is over");
            if (State.Sessions.TryGetValue(id, out var run) && run.Launch.Provider != "gemini" && WslPaths.Parse(run.Cwd, WslShare) is null) folders[id] = run.Cwd;
        }
        var results = await shown.RetireQuietlyAsync(done, "delete", stays: record => RunThreadStays(record.Id));
        TellUndeleted(done, results);
        foreach (var id in done.Where(id => !State.Sessions.ContainsKey(id)))
        {
            if (HeldMessages.TakeFor(Held, id) is { Count: > 0 } dropped)
            {
                SaveHeld();
                foreach (var message in dropped)
                    _ = TellSenderAsync(message.AskerId, $"[Reframe: your message to \"{message.TargetName}\" was not delivered: its scheduled run is over, and the thread was deleted.]");
                TaskLog($"wake: {dropped.Count} held message(s) for the finished run thread {id} dropped");
            }
            // A durable cron job it made (a watchdog) would outlive it and fire in the folder's other threads.
            if (folders.TryGetValue(id, out var cwd) && File.Exists(Path.Combine(cwd, ".claude", "scheduled_tasks.json"))) RemoveOrphanCronJobs(cwd, id);
        }
    }
}
