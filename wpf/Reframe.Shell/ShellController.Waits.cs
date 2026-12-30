using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Threads that wait for a GitHub run, checks or a gate job (<see cref="Waits"/>, docs/monitor-spec.md). A wait is a scheduled task with
/// <c>wait_for</c>: its target is looked at once a minute, one look for all the threads that wait for it, and the result is its only run
/// (PendingRun), delivered as any task's: an ended thread is resumed, a paused one gets it after Continue, a stop of Reframe keeps it. Then the
/// task is deleted. A thread that waits has not stopped: here is also what the windows, the other threads and its opener are told of it.
/// </summary>
sealed partial class ShellController
{
    const int WaitDeliveries = 5;

    /// <summary>The looks at one target, for every wait that has it.</summary>
    sealed class TargetLooks
    {
        /// <summary>Not before; at once for one not looked at since the start.</summary>
        public DateTimeOffset Next { get; set; }
        public int Failures { get; set; }
        public bool Running { get; set; }
    }

    readonly Dictionary<string, TargetLooks> looks = [];
    /// <summary>Results that could not be given (the thread did not start): how often it was tried, and when it is again. They are kept with their task.</summary>
    readonly Dictionary<string, (int Tries, DateTimeOffset Next)> undelivered = [];
    /// <summary>Waits that are over while their file could not be deleted yet: not looked at again, so that nothing is told twice.</summary>
    readonly Dictionary<string, ScheduledTask> over = [];
    string? hostProgram;

    /// <summary>One look at a target; the tests give their own answers.</summary>
    internal Func<string, Task<WaitAnswer>>? WaitLook { get; set; }
    /// <summary>What waits for the thread to take it.</summary>
    internal List<PendingRun> RunsFor(string sessionId) => [.. pendingRuns.Values.Where(r => r.Task.TargetThreadId == sessionId).OrderBy(r => r.Order)];

    /// <summary>By the host's program: it reads GitHub's and the Coordinator's answers also when a thread sets up a wait.</summary>
    async Task<WaitAnswer> LookAtAsync(string target)
    {
        if (App.HostProgram is not { } find) return new(WaitState.Failed, "Reframe's host program was not found");
        var outcome = await Task.Run(() =>
        {
            if (hostProgram is null || !File.Exists(hostProgram)) hostProgram = find();
            return RunWatchCommandAsync([hostProgram, "--wait-look", target], null);
        });
        return outcome switch
        {
            { TimedOut: true } => new(WaitState.Failed, "the look timed out"),
            { Exit: 0 } => WaitAnswer.Of(outcome.Output),
            _ => new(WaitState.Failed, $"the look did not run: {Short(outcome.Error)}"),
        };
    }

    /// <summary>At each tick. The looks go on while a thread is paused (the gates list an ended job for an hour only): the result waits for Continue.</summary>
    internal void TickWaits(DateTimeOffset now)
    {
        foreach (var task in tasks.Where(t => t.IsWait && !over.ContainsKey(t.Id)).ToList())
            // Its thread was deleted or archived.
            if (State.Sessions.Count > 0 && !State.Sessions.ContainsKey(task.TargetThreadId)) EndWait(task, "its thread is not in Reframe any more");
        foreach (var task in over.Values.ToList()) EndWait(task, "deleted now");
        foreach (var (id, kept) in undelivered.ToList())
        {
            if (kept.Next > now || pendingRuns.ContainsKey(id)) continue;
            if (tasks.Find(t => t.Id == id) is not { } task || Watches.ReadState(TasksDir, id) is not { Pending: { Count: > 0 } result }) undelivered.Remove(id);
            else WakeWatch(task, result);
        }
        var targets = tasks.Where(Looked).GroupBy(t => t.WaitFor!).Select(g => g.Key).ToHashSet();
        foreach (var target in looks.Where(l => !l.Value.Running && !targets.Contains(l.Key)).Select(l => l.Key).ToList()) looks.Remove(target);
        foreach (var target in targets)
        {
            if (!looks.TryGetValue(target, out var seen)) looks[target] = seen = new TargetLooks();
            if (!seen.Running && seen.Next <= now) _ = LookForAsync(target, seen, now);
        }
    }

    /// <summary>It still waits: its result is neither found nor told.</summary>
    bool Looked(ScheduledTask task) =>
        task is { IsWait: true, Active: true } && !pendingRuns.ContainsKey(task.Id) && !undelivered.ContainsKey(task.Id) && !over.ContainsKey(task.Id);

    async Task LookForAsync(string target, TargetLooks seen, DateTimeOffset now)
    {
        seen.Running = true;
        try
        {
            var answer = await (WaitLook ?? LookAtAsync)(target);
            if (Quitting) return;
            seen.Failures = answer.State == WaitState.Failed ? seen.Failures + 1 : 0;
            if (answer.State != WaitState.Going) TaskLog($"wait {target}: {answer.State}{(answer.State == WaitState.Failed ? $" ({seen.Failures} in a row)" : "")}");
            foreach (var known in tasks.Where(t => t.WaitFor == target && Looked(t)).ToList())
                // As it is now. One set up since the look began (a run that was started again) is not told what was before it.
                if (ScheduledTasks.Read(TasksDir, known.Id) is { } task && task.WaitFor == target && task.UpdatedAt <= now.ToUnixTimeMilliseconds())
                    Seen(task, answer, seen.Failures, now);
        }
        catch (Exception e)
        {
            // A file that could not be written: looked at again.
            TaskLog($"wait {target}: {e.GetType().Name}: {e.Message}");
        }
        finally
        {
            seen.Next = now + Watches.Backoff(Waits.Every, seen.Failures);
            seen.Running = false;
        }
    }

    void Seen(ScheduledTask task, WaitAnswer answer, int failures, DateTimeOffset now)
    {
        if (answer.State is WaitState.Ended or WaitState.Gone)
        {
            WakeWatch(task, [answer.State == WaitState.Gone ? Waits.GoneText(answer.Text) : answer.Text]);
            return;
        }
        // A paused thread is told once it goes on, if it is still so.
        if (Paused(task.TargetThreadId)) return;
        if (answer.State == WaitState.Failed && failures >= Waits.FailuresTold) TellOnce(task, "failing", Waits.FailingText(task, answer.Text), now);
        else if (answer.State == WaitState.Going && now - DateTimeOffset.FromUnixTimeMilliseconds(task.UpdatedAt) >= TimeSpan.FromMinutes(task.TellAfter))
            TellOnce(task, "long", Waits.LongText(task), now);
    }

    /// <summary>A note about a wait that goes on: once for each wait, over restarts too.</summary>
    void TellOnce(ScheduledTask task, string what, string text, DateTimeOffset now)
    {
        var state = Watches.ReadState(TasksDir, task.Id) ?? new WatchState("", [], 0);
        // A wait that was set up again is another one.
        var mark = task.UpdatedAt.ToString(System.Globalization.CultureInfo.InvariantCulture);
        if (state.Items.GetValueOrDefault(what) == mark) return;
        state.Items[what] = mark;
        Watches.WriteState(TasksDir, task.Id, state);
        _ = AdvanceAsync(WakeRun(new HeldMessage(task.TargetThreadId, task.Name, "", "Reframe", text, now.ToUnixTimeMilliseconds()), resume: true));
    }

    /// <summary>Its result was typed in, or could not be (<see cref="Finish"/>).</summary>
    void WaitFinished(PendingRun run, bool delivered, string result)
    {
        var task = run.Task;
        if (delivered)
        {
            taskActive[task.TargetThreadId] = new TaskActivity(DateTimeOffset.Now) { SeenBusy = StatusOf(task.TargetThreadId) is "busy" or "background" };
            EndWait(task, result);
            return;
        }
        var tries = undelivered.GetValueOrDefault(task.Id).Tries + 1;
        if (!State.Sessions.ContainsKey(task.TargetThreadId) || tries >= WaitDeliveries)
        {
            toasts?.Show(task.TargetThreadId, $"Not told to its thread: {task.WaitWhat}", $"{result}. {string.Join(' ', run.WatchItems ?? [])}");
            EndWait(task, result);
            return;
        }
        TaskLog($"{task.Id}: {result}; its result is given again");
        undelivered[task.Id] = (tries, DateTimeOffset.Now + Watches.Backoff(Waits.Every, tries));
        KeepItems(task, run.WatchItems ?? []);
        TasksChanged?.Invoke();
    }

    /// <summary>The wait is over, and its task is deleted, unless its thread has set up the same one again meanwhile (its run was started again).</summary>
    void EndWait(ScheduledTask task, string why)
    {
        DropRun(task.Id);
        undelivered.Remove(task.Id);
        try
        {
            if (ScheduledTasks.Read(TasksDir, task.Id) is { } now && now.UpdatedAt != task.UpdatedAt) File.Delete(Path.Combine(TasksDir, task.Id, Watches.StateFile));
            else ScheduledTasks.Delete(TasksDir, task.Id);
            over.Remove(task.Id);
            TaskLog($"{task.Id}: the wait is over: {why}");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            over[task.Id] = task;
            TaskLog($"{task.Id}: the wait is over ({why}), not deleted yet: {e.Message}");
        }
        ReloadTasks();
    }

    /// <summary>"Stop waiting": the thread's waits are deleted. The work itself is left alone.</summary>
    public void StopWaits(string sessionId)
    {
        foreach (var task in tasks.Where(t => t.IsWait && t.TargetThreadId == sessionId).ToList()) DeleteTask(task);
    }

    // ---------- what a waiting thread shows ----------

    /// <summary>Session id → what it waits for, as the windows and the other threads were last told.</summary>
    Dictionary<string, WaitDisplay> waiting = [];

    /// <summary>What the thread waits for: a wait it set up, or a one-time task of its own that is due soon. It goes on by itself then.</summary>
    public WaitDisplay? WaitOf(string sessionId) => waiting.GetValueOrDefault(sessionId);

    /// <summary>Its status in the chat view's strip of threads at work: one that waits goes on by itself, so it is among them.</summary>
    public string WorkStatusOf(string sessionId) =>
        StatusOf(sessionId) is var status && status is "idle" or "ended" && WaitOf(sessionId) is not null ? "scheduled" : status;

    /// <summary>What the strip says it does: its background work, or what it waits for.</summary>
    public (string Label, DateTime Since)? WorkOf(string sessionId) =>
        WorkStatusOf(sessionId) == "scheduled" && WaitOf(sessionId) is { } wait ? ($"for {wait.What}", wait.Since.UtcDateTime) : BackgroundWorkOf(sessionId);

    /// <summary>A capture's or a test's tasks: nothing is saved nor run.</summary>
    internal void SetCapturedTasks(IEnumerable<ScheduledTask> captured)
    {
        tasks = [.. captured];
        SyncWaits();
    }

    /// <summary>Works out again who waits: after a change of the tasks, and at each tick (a one-time task comes near).</summary>
    void SyncWaits()
    {
        var now = DateTimeOffset.Now;
        var found = new Dictionary<string, WaitDisplay>();
        foreach (var own in tasks.Where(t => t.Active && State.Sessions.ContainsKey(t.TargetThreadId)).GroupBy(t => t.TargetThreadId))
            if (Waits.Of(own.Where(t => t.IsWait && !over.ContainsKey(t.Id)), own.Select(t => (Task: t, At: OneTimeAt(t, now))).Where(t => t.At is not null).Select(t => (t.Task, t.At!.Value)), now) is { } wait)
                found[own.Key] = wait;
        var before = waiting;
        waiting = found;
        foreach (var id in before.Keys.Union(found.Keys).Where(id => before.GetValueOrDefault(id) != found.GetValueOrDefault(id)).ToList())
        {
            WakeupsChanged(id);
            CaptureWindow?.HostStatusChanged(id);
            PauseChanged(id);
            if (!found.ContainsKey(id)) WaitsNoMore(id);
        }
    }

    /// <summary>When the thread's one-time task is due, if it counts as waiting for it (<see cref="Waits.IsOneTime"/>), also while its run waits to be given.</summary>
    DateTimeOffset? OneTimeAt(ScheduledTask task, DateTimeOffset now)
    {
        if (task.IsWait || task.IsWatch || task.NewChat) return null;
        var due = ScheduledTasks.NextDue(task, pendingRuns.GetValueOrDefault(task.Id)?.Before ?? ScheduledTasks.ReadRuns(TasksDir, task.Id));
        return Waits.IsOneTime(task, due, now) ? due : null;
    }

    /// <summary>A stopped thread waits for nothing more. When that is because the wait was ended and not because it was given its result, no turn
    /// follows whose stop tells its opener: the stop it made counts now.</summary>
    void WaitsNoMore(string sessionId)
    {
        if (Quitting || !Writable || !State.Sessions.TryGetValue(sessionId, out var record) || record.ReportWaits is not { } waits || !waits.Any(w => w.Started == true)) return;
        if (Stopped(Runs(sessionId) ? StatusOf(sessionId) : "ended")) _ = PassLastTurnAsync(sessionId, Stop(sessionId), restored: false);
    }
}
