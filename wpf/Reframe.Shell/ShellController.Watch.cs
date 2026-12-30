using System.Diagnostics;
using System.IO;
using System.Text;
using System.Text.Json;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Command watches (<see cref="Watches"/>): at each run of a watch task its command (or its built-in source's gh
/// command) runs off the UI thread, no shell, in its thread's folder, for at most a minute; new or changed items become a
/// wake delivered as any task's run (PendingRun), merged into the one still waiting if there is one. A failed command
/// is a source error: no wake, and the next runs back off.
/// </summary>
sealed partial class ShellController
{
    const int WatchOutputCap = 64 * 1024;
    const int WatchErrorCap = 4 * 1024;
    static readonly TimeSpan WatchTimeout = TimeSpan.FromSeconds(60);

    /// <summary>The watches whose command runs now (never two runs of one watch at once).</summary>
    readonly HashSet<string> watchesRunning = [];

    /// <summary>A command's end: its exit code (null: it did not start, or timed out), its output (cut at the cap) and
    /// its error output (cut small).</summary>
    sealed record WatchOutcome(int? Exit, string Output, bool Truncated, string Error, bool TimedOut);

    /// <summary>Starts a look once it is noted in the watch's folder; an <see cref="IOException"/> when that could not be done.</summary>
    void PollWatch(ScheduledTask task, DateTimeOffset now)
    {
        ScheduledTasks.Start(TasksDir, task, now.ToUnixTimeMilliseconds());
        watchesRunning.Add(task.Id);
        _ = PollWatchAsync(LookOf(task));
    }

    /// <summary>A look at a watch: the task and its thread's folder as they were when its command was started.</summary>
    internal sealed record WatchLook(ScheduledTask Task, string? Folder);

    internal WatchLook LookOf(ScheduledTask task) =>
        new(task, State.Sessions.TryGetValue(task.TargetThreadId, out var record) && Directory.Exists(record.Cwd) ? record.Cwd : null);

    async Task PollWatchAsync(WatchLook look)
    {
        var task = look.Task;
        try
        {
            WatchSource? source = null;
            List<string> argv;
            if (task.WatchSource is { } text)
            {
                source = WatchSources.Parse(text, out var problem);
                if (source is null)
                {
                    WatchFailed(look, $"source error: {problem}");
                    return;
                }
                argv = WatchSources.Argv(source);
            }
            else argv = [.. task.Watch!];
            var outcome = await Task.Run(() => RunWatchCommandAsync(argv, look.Folder));
            if (outcome.TimedOut)
            {
                WatchFailed(look, "source error: timed out after 60 s");
                return;
            }
            if (outcome.Exit != 0)
            {
                var why = source is not null ? WatchSources.GhProblem(outcome.Exit, outcome.Error)
                    : outcome.Exit is null ? $"did not start: {Short(outcome.Error)}"
                    : $"exit {outcome.Exit}{(outcome.Error.Trim().Length > 0 ? ": " + Short(outcome.Error) : "")}";
                WatchFailed(look, $"source error: {why}");
                return;
            }
            var output = outcome.Output;
            if (outcome.Truncated)
            {
                // The last line may be cut in half: it is left out.
                var cut = output.LastIndexOf('\n');
                output = cut < 0 ? "" : output[..cut];
            }
            if (source is not null)
            {
                try
                {
                    output = WatchSources.Format(source, output);
                }
                catch (JsonException)
                {
                    WatchFailed(look, "source error: gh: unreadable output");
                    return;
                }
            }
            WatchSucceeded(look, Watches.ParseItems(output), outcome.Truncated, source?.NewOnly == true, source?.BaselineNone == true);
        }
        catch (Exception e)
        {
            WatchFailed(look, $"source error: {e.GetType().Name}");
        }
        finally
        {
            watchesRunning.Remove(task.Id);
            TasksChanged?.Invoke();
        }
    }

    static string Short(string text)
    {
        var flat = string.Join(' ', text.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries));
        return flat.Length > 200 ? flat[..200] + "…" : flat;
    }

    /// <summary>The watch as it is now, for the answer of <paramref name="look"/>; null when that answer is of no use any more: the task is gone, no
    /// watch, looks at something else, or runs for another thread or in another folder (#1093, #1101). Under the lock.</summary>
    ScheduledTask? Answered(WatchLook look)
    {
        var asked = look.Task;
        if (ScheduledTasks.Read(TasksDir, asked.Id) is { IsWatch: true } now && now.CreatedAt == asked.CreatedAt && now.TargetThreadId == asked.TargetThreadId
            && Watches.CommandKey(now) == Watches.CommandKey(asked) && LookOf(now).Folder == look.Folder) return now;
        TaskLog($"watch {asked.Id}: changed, moved or deleted while its command ran; the answer is dropped");
        return null;
    }

    /// <summary>What a look found, in one hold of the lock from the reading of the task on, so that no edit comes between; nothing of it is noted when
    /// a file cannot be read or written, and the next look finds it again. Returns the new run, which is given after the hold.</summary>
    PendingRun? Note(WatchLook look, Func<ScheduledTask, PendingRun?> note)
    {
        try
        {
            using var held = TasksLock.Hold(TasksDir);
            return Answered(look) is { } task ? note(task) : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"watch {look.Task.Id}: its look is not noted: {e.Message}");
            return null;
        }
    }

    /// <summary>Writes a look's state and history, or neither.</summary>
    static void WriteLook(ScheduledTask task, WatchState state, Func<TaskRuns, TaskRuns> change)
    {
        var before = ScheduledTasks.History(TasksDir, task.Id);
        ScheduledTasks.WriteRuns(TasksDir, task.Id, change(before));
        try
        {
            Watches.WriteState(TasksDir, task.Id, state);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            ScheduledTasks.WriteRuns(TasksDir, task.Id, before);
            throw;
        }
    }

    static Func<TaskRuns, TaskRuns> Result(string result) => runs => runs with { LastResult = result, LastResultAt = DateTimeOffset.Now.ToUnixTimeMilliseconds() };

    internal void WatchFailed(WatchLook look, string why) => Note(look, task =>
    {
        var state = Watches.ReadState(TasksDir, task.Id);
        var failures = Watches.FailuresOf(state, task) + 1;
        var failing = Watches.CommandKey(task);
        var factor = 1 << Math.Min(failures, 3);
        why = Short(why);
        // A source error keeps the items seen (and whether this is still the baseline).
        WriteLook(task, state is null ? new WatchState("", [], failures, failing) : state with { Failures = failures, Failing = failing },
            Result($"{why} · backing off (×{factor}, failure {failures} in a row)"));
        // No item text; error output only as the short reason (at most 200 characters).
        TaskLog($"watch {task.Id}: {why}, failure {failures}");
        return null;
    });

    internal void WatchSucceeded(WatchLook look, List<KeyValuePair<string, string>> items, bool truncated, bool newOnly, bool baselineNone)
    {
        if (Note(look, task => Found(task, items, truncated, newOnly, baselineNone)) is { } run) GiveWake(run);
    }

    /// <summary>Notes the items of a look and returns the run that brings the new ones, if they need one of their own. Under the lock.</summary>
    PendingRun? Found(ScheduledTask task, List<KeyValuePair<string, string>> items, bool truncated, bool newOnly, bool baselineNone)
    {
        var state = Watches.ReadState(TasksDir, task.Id);
        var command = Watches.CommandKey(task);
        // A first run, or one after the command changed (or after only source errors), is a baseline: it wakes
        // nothing, unless baseline=none (then all its items are new).
        var baseline = state is null || state.Command != command;
        var added = Watches.NewItems(baseline ? null : state!.Items, items, newOnly, baselineNone || task.WatchBaselineNone);
        var waiting = pendingRuns.GetValueOrDefault(task.Id);
        if (added.Count > 0 && waiting is { WatchItems: null })
        {
            // From before the task became a watch. Nothing is noted as seen, so the next look finds it again.
            TaskLog($"watch {task.Id}: {added.Count} new, left for the next look: an earlier run of the task still waits for its thread");
            return null;
        }
        var note = truncated ? " (output cut at 64 KiB)" : "";
        // A wake kept at a stop and not claimed yet stays kept.
        WriteLook(task, new WatchState(command, items.ToDictionary(i => i.Key, i => i.Value), 0, Pending: state?.Pending),
            added.Count == 0 ? Result(baseline ? $"baseline: {items.Count} items{note}" : $"checked: {items.Count} items, none new{note}")
            : waiting is not null ? Result($"{added.Count} new merged into the wake waiting for its thread{note}")
            : runs => runs with { Runs = runs.Runs + 1 });
        TaskLog($"watch {task.Id}: {items.Count} items, {added.Count} new{(baseline ? " (baseline)" : "")}{note}");
        if (added.Count == 0) return null;
        if (waiting is null) return QueueWake(task, added);
        waiting.Found(added);
        return null;
    }

    PendingRun QueueWake(ScheduledTask task, List<string> items) => pendingRuns[task.Id] = new PendingRun(task, DateTimeOffset.Now) { WatchItems = items };

    /// <summary>A watch's run with what it found.</summary>
    void WakeWatch(ScheduledTask task, List<string> items)
    {
        ChangeRuns(task, runs => runs with { Runs = runs.Runs + 1 });
        GiveWake(QueueWake(task, items));
    }

    /// <summary>Notes something in the task's history. One that cannot be read stays as it is: written over as an empty one, the task would be due
    /// again (#1105).</summary>
    static void ChangeRuns(ScheduledTask task, Func<TaskRuns, TaskRuns> change)
    {
        TaskRuns runs;
        try
        {
            runs = ScheduledTasks.History(TasksDir, task.Id);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"{task.Id}: its history cannot be read and stays as it is: {e.Message}");
            return;
        }
        ScheduledTasks.WriteRuns(TasksDir, task.Id, change(runs));
    }

    void GiveWake(PendingRun run)
    {
        TasksChanged?.Invoke();
        _ = AdvanceAsync(run);
    }

    /// <summary>The watch wakes that had not reached their thread when the shell last stopped: queued again as the
    /// watch's own runs (in its thread, or a new one with its model); a wait's result as well.</summary>
    internal void RestoreWatchWakes()
    {
        foreach (var task in tasks)
        {
            WatchState? state;
            try
            {
                state = Watches.ReadState(TasksDir, task.Id);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                Unclaimed(task, $"whether a wake was kept at the last stop could not be read ({e.Message}); one that was");
                continue;
            }
            if (state is not { Pending: { Count: > 0 } items }) continue;
            var waiting = pendingRuns.GetValueOrDefault(task.Id);
            if (waiting is { WatchItems: null }) continue;
            try
            {
                Watches.WriteState(TasksDir, task.Id, state with { Pending = null, PendingFor = null });
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // Not claimed: it stays kept (the watch's checks keep it too) and is given at a later start, once only.
                Unclaimed(task, $"the wake kept at the last stop could not be claimed ({e.Message}); it");
                continue;
            }
            if (task.IsWait && (state.PendingFor ?? task.UpdatedAt) != task.UpdatedAt)
            {
                TaskLog($"{task.Id}: set up again since; the result of before is dropped");
                continue;
            }
            // Behind the one that is looked for.
            if (waiting is not null) waiting.Found(items);
            else pendingRuns[task.Id] = new PendingRun(task, DateTimeOffset.Now) { WatchItems = items };
            TaskLog($"watch {task.Id}: the wake kept at the last stop ({items.Count} items) waits for its thread again");
        }
        // A wait's saved result is tried at the next tick, before its target is looked at again: that can be gone by now (#1117).
        void Unclaimed(ScheduledTask task, string what)
        {
            TaskLog($"watch {task.Id}: {what} waits for the next {(task.IsWait ? "tick" : "start")}");
            if (task.IsWait) undelivered[WaitKey.Of(task)] = default;
        }
    }

    /// <summary>Runs the argv (no shell, no window) and reads its output, at most 64 KiB of it (the rest is read and
    /// dropped, so a chatty command does not block on a full pipe); after a minute its whole process tree is killed.</summary>
    static async Task<WatchOutcome> RunWatchCommandAsync(IReadOnlyList<string> argv, string? cwd)
    {
        var program = Watches.ProgramOf(argv[0], Environment.GetEnvironmentVariable("CLAUDE_CODE_GIT_BASH_PATH"),
            Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), File.Exists);
        var info = new ProcessStartInfo(program)
        {
            UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
            RedirectStandardInput = true, StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8,
        };
        foreach (var a in argv.Skip(1)) info.ArgumentList.Add(a);
        if (cwd is not null) info.WorkingDirectory = cwd;
        Process? process;
        try
        {
            process = Process.Start(info);
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or IOException)
        {
            return new WatchOutcome(null, "", false, e.Message, false);
        }
        if (process is null) return new WatchOutcome(null, "", false, "not started", false);
        using (process)
        {
            process.StandardInput.Close();
            var stdout = ReadCappedAsync(process.StandardOutput, WatchOutputCap);
            var stderr = ReadCappedAsync(process.StandardError, WatchErrorCap);
            using var timeout = new CancellationTokenSource(WatchTimeout);
            try
            {
                await process.WaitForExitAsync(timeout.Token);
            }
            catch (OperationCanceledException)
            {
                try { process.Kill(entireProcessTree: true); } catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception) { }
                return new WatchOutcome(null, "", false, "", true);
            }
            var (output, truncated) = await stdout;
            var (error, _) = await stderr;
            return new WatchOutcome(process.ExitCode, output, truncated, error, false);
        }
    }

    static async Task<(string Text, bool Truncated)> ReadCappedAsync(StreamReader reader, int cap)
    {
        var sb = new StringBuilder();
        var buffer = new char[4096];
        var truncated = false;
        int read;
        while ((read = await reader.ReadAsync(buffer, 0, buffer.Length)) > 0)
        {
            var room = cap - sb.Length;
            if (room <= 0)
            {
                truncated = true;
                continue;
            }
            if (read > room) truncated = true;
            sb.Append(buffer, 0, Math.Min(read, room));
        }
        return (sb.ToString(), truncated);
    }
}
