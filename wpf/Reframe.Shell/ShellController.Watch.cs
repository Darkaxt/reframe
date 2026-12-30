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

    void PollWatch(ScheduledTask task, TaskRuns runs, DateTimeOffset now)
    {
        watchesRunning.Add(task.Id);
        ScheduledTasks.WriteRuns(TasksDir, task.Id, runs with { LastRunAt = now.ToUnixTimeMilliseconds() });
        var cwd = State.Sessions.TryGetValue(task.TargetThreadId, out var record) && Directory.Exists(record.Cwd) ? record.Cwd : null;
        _ = PollWatchAsync(task, cwd);
    }

    async Task PollWatchAsync(ScheduledTask task, string? cwd)
    {
        try
        {
            WatchSource? source = null;
            List<string> argv;
            if (task.WatchSource is { } text)
            {
                source = WatchSources.Parse(text, out var problem);
                if (source is null)
                {
                    WatchFailed(task, $"source error: {problem}");
                    return;
                }
                argv = WatchSources.Argv(source);
            }
            else argv = [.. task.Watch!];
            var outcome = await Task.Run(() => RunWatchCommandAsync(argv, cwd));
            if (outcome.TimedOut)
            {
                WatchFailed(task, "source error: timed out after 60 s");
                return;
            }
            if (outcome.Exit != 0)
            {
                var why = source is not null ? WatchSources.GhProblem(outcome.Exit, outcome.Error)
                    : outcome.Exit is null ? $"did not start: {Short(outcome.Error)}"
                    : $"exit {outcome.Exit}{(outcome.Error.Trim().Length > 0 ? ": " + Short(outcome.Error) : "")}";
                WatchFailed(task, $"source error: {why}");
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
                    WatchFailed(task, "source error: gh: unreadable output");
                    return;
                }
            }
            WatchSucceeded(task, Watches.ParseItems(output), outcome.Truncated, source?.NewOnly == true, source?.BaselineNone == true || task.WatchBaselineNone);
        }
        catch (Exception e)
        {
            WatchFailed(task, $"source error: {e.GetType().Name}");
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

    void WatchFailed(ScheduledTask task, string why)
    {
        var state = Watches.ReadState(TasksDir, task.Id);
        var failures = Watches.FailuresOf(state, task) + 1;
        var failing = Watches.CommandKey(task);
        try
        {
            // A source error keeps the items seen (and whether this is still the baseline).
            Watches.WriteState(TasksDir, task.Id, state is null ? new WatchState("", [], failures, failing) : state with { Failures = failures, Failing = failing });
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"watch {task.Id}: state not saved: {e.Message}");
        }
        var factor = 1 << Math.Min(failures, 3);
        why = Short(why);
        SetWatchResult(task, $"{why} · backing off (×{factor}, failure {failures} in a row)");
        // No item text; error output only as the short reason (at most 200 characters).
        TaskLog($"watch {task.Id}: {why}, failure {failures}");
    }

    internal void WatchSucceeded(ScheduledTask task, List<KeyValuePair<string, string>> items, bool truncated, bool newOnly, bool baselineNone)
    {
        // While the command ran, its id became another task's, or the task was changed: a run that is no watch's keeps its place (#1092). Nothing is
        // noted as seen, so a watch finds it again at its next look.
        if (pendingRuns.GetValueOrDefault(task.Id) is { Task.IsWatch: false })
        {
            TaskLog($"watch {task.Id}: not taken in: the run of a task that is no watch waits under its id");
            return;
        }
        var state = Watches.ReadState(TasksDir, task.Id);
        var command = Watches.CommandKey(task);
        // A first run, or one after the command changed (or after only source errors), is a baseline: it wakes
        // nothing, unless baseline=none (then all its items are new).
        var baseline = state is null || state.Command != command;
        var added = Watches.NewItems(baseline ? null : state!.Items, items, newOnly, baselineNone);
        try
        {
            // A wake kept at a stop and not claimed yet stays kept.
            Watches.WriteState(TasksDir, task.Id, new WatchState(command, items.ToDictionary(i => i.Key, i => i.Value), 0, Pending: state?.Pending));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"watch {task.Id}: state not saved: {e.Message}");
            return;
        }
        TaskLog($"watch {task.Id}: {items.Count} items, {added.Count} new{(baseline ? " (baseline)" : "")}{(truncated ? " (output cut at 64 KiB)" : "")}");
        var note = truncated ? " (output cut at 64 KiB)" : "";
        if (added.Count == 0)
        {
            SetWatchResult(task, baseline ? $"baseline: {items.Count} items{note}" : $"checked: {items.Count} items, none new{note}");
            return;
        }
        if (pendingRuns.TryGetValue(task.Id, out var waiting) && waiting.WatchItems is not null)
        {
            waiting.Found(added);
            SetWatchResult(task, $"{added.Count} new merged into the wake waiting for its thread{note}");
            return;
        }
        WakeWatch(task, added);
    }

    /// <summary>A watch's run with what it found.</summary>
    void WakeWatch(ScheduledTask task, List<string> items)
    {
        var runs = ScheduledTasks.ReadRuns(TasksDir, task.Id);
        ScheduledTasks.WriteRuns(TasksDir, task.Id, runs with { Runs = runs.Runs + 1 });
        var run = new PendingRun(task, DateTimeOffset.Now) { WatchItems = items };
        pendingRuns[task.Id] = run;
        TasksChanged?.Invoke();
        _ = AdvanceAsync(run);
    }

    /// <summary>The watch wakes that had not reached their thread when the shell last stopped: queued again as the
    /// watch's own runs (in its thread, or a new one with its model); a wait's result as well.</summary>
    internal void RestoreWatchWakes()
    {
        foreach (var task in tasks)
        {
            if (Watches.ReadState(TasksDir, task.Id) is not { Pending: { Count: > 0 } items } state) continue;
            var waiting = pendingRuns.GetValueOrDefault(task.Id);
            if (waiting is { WatchItems: null }) continue;
            try
            {
                Watches.WriteState(TasksDir, task.Id, state with { Pending = null, PendingFor = null });
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // Not claimed: it stays kept (the watch's checks keep it too) and is given at a later start, once only.
                TaskLog($"watch {task.Id}: the wake kept at the last stop could not be claimed ({e.Message}); it waits for the next start");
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
    }

    void SetWatchResult(ScheduledTask task, string result)
    {
        var runs = ScheduledTasks.ReadRuns(TasksDir, task.Id);
        ScheduledTasks.WriteRuns(TasksDir, task.Id, runs with { LastResult = result, LastResultAt = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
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
