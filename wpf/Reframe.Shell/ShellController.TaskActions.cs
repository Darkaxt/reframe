using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What the user does to the scheduled tasks in the window (the tasks panel, the chat view, the menus). Each action carries the tasks as
/// they were shown: a task that was changed or deleted since stays as it is, and the user is told (#1089). What is in memory follows only once
/// the file was changed (#1090).</summary>
sealed partial class ShellController
{
    /// <summary>A task could not be read at the last <see cref="ReloadTasks"/> and is not in the list: they are read again at each tick until all were.</summary>
    bool tasksUnread;

    /// <summary>An action that was not carried out, as the toast tells it (title, text); for the tests.</summary>
    internal Action<string, string>? ActionRefused { get; set; }

    /// <summary>Does it to each of the tasks, tells of those it was not done to, and reads the tasks again.</summary>
    /// <param name="refused">The toast's words before the names: "Not deleted".</param>
    /// <param name="change">Changes the file first, then what is in memory.</param>
    void Act(string refused, IEnumerable<ScheduledTask> chosen, Action<ScheduledTask> change)
    {
        var left = new List<(ScheduledTask Task, string Why)>();
        foreach (var task in chosen)
            try
            {
                change(task);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                TaskLog($"{task.Id}: {refused}: {e.Message}");
                left.Add((task, e.Message));
            }
        if (left.Count > 0)
        {
            // One toast for all: a thread's newer one takes the place of the one before.
            var (title, text) = ($"{refused}: {string.Join(", ", left.Select(l => l.Task.Name))}", $"Nothing was changed: {string.Join("; ", left.Select(l => l.Why).Distinct())}");
            toasts?.Show(left[0].Task.TargetThreadId, title, text);
            ActionRefused?.Invoke(title, text);
        }
        ReloadTasks();
    }

    /// <summary>Drops the run queued for the task as it was then, not one of another task that has its id by now.</summary>
    void DropRunOf(ScheduledTask task)
    {
        if (pendingRuns.GetValueOrDefault(task.Id) is { } run && run.Task.UpdatedAt == task.UpdatedAt && run.Task.TargetThreadId == task.TargetThreadId) DropRun(task.Id);
    }

    /// <summary>Run now, or a watch's Check now: taken at once, the schedule going on from now.</summary>
    public void RunTaskNow(ScheduledTask chosen) => Act(chosen.IsWatch ? "Not checked" : "Not run", [chosen], task =>
    {
        if (KeptPending) throw new IOException("Reframe is still reading the messages it kept; try again in a minute");
        // Nothing to start, but the user is told when it is another task by now.
        if (task.IsWait || (task.IsWatch ? watchesRunning.Contains(task.Id) : pendingRuns.ContainsKey(task.Id))) ScheduledTasks.Check(TasksDir, task);
        else if (task.IsWatch) PollWatch(task, DateTimeOffset.Now);
        else
        {
            Take(task, DateTimeOffset.Now, "run now");
            if (pendingRuns.TryGetValue(task.Id, out var run)) _ = AdvanceAsync(run);
        }
    });

    public void SetTaskStatus(ScheduledTask task, bool active) =>
        Act(active ? "Not resumed" : "Not paused", [task], t => Change(t, new Dictionary<string, object> { ["status"] = active ? "ACTIVE" : "PAUSED" }));

    /// <summary>The tasks panel's Edit.</summary>
    public void ChangeTask(ScheduledTask task, IReadOnlyDictionary<string, object> changes) => Act("Not changed", [task], t => Change(t, changes));

    static void Change(ScheduledTask task, IReadOnlyDictionary<string, object> changes) =>
        ScheduledTasks.Update(TasksDir, task, changes, DateTimeOffset.Now.ToUnixTimeMilliseconds());

    /// <summary>The thread's tasks that another thread can take over. A wait is not one: it tells the thread that set it up.</summary>
    public List<ScheduledTask> MovableTasks(string sessionId) => [.. tasks.Where(t => t.TargetThreadId == sessionId && !t.IsWait)];

    /// <summary>Hands tasks to another thread: they run there from now on.</summary>
    public void MoveTasks(IEnumerable<ScheduledTask> chosen, string threadId) => Act("Not moved", chosen.Where(t => !t.IsWait && t.TargetThreadId != threadId), task =>
    {
        Change(task, new Dictionary<string, object> { ["target_thread_id"] = threadId });
        DropRunOf(task);
        TaskLog($"{task.Id}: moved from {task.TargetThreadId} to {threadId}");
    });

    public void DeleteTask(ScheduledTask task) => Delete("Not deleted", [task]);

    /// <summary>The thread's waits, as "Stop waiting" is offered for them.</summary>
    public List<ScheduledTask> WaitsFor(string sessionId) => [.. tasks.Where(t => t.IsWait && t.TargetThreadId == sessionId)];

    /// <summary>"Stop waiting": the waits are deleted. The work itself is left alone.</summary>
    public void StopWaits(IEnumerable<ScheduledTask> waits) => Delete("Not stopped", waits);

    void Delete(string refused, IEnumerable<ScheduledTask> chosen) => Act(refused, chosen, task =>
    {
        ScheduledTasks.Delete(TasksDir, task);
        DropRunOf(task);
        TaskLog($"{task.Id}: deleted in the window");
    });
}
