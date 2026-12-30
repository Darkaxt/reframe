using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Messages that got their Enter while the screen did not tell what became of it (<see cref="UnsureDelivery"/>): they stay in their thread's
/// queue, are not typed in again, and hold what waits behind them until it is known, or whoever sent them is told that it is not.</summary>
sealed partial class ShellController
{
    /// <summary>The process that a thread's client is; 0 when it does not run.</summary>
    int ProcessOf(string sessionId) => HostSessions.TryGetValue(sessionId, out var hosted) && hosted.ExitCode is null ? hosted.Pid : 0;

    /// <summary>What was typed into the thread and is not known to have arrived.</summary>
    UnsureDelivery? UnsureIn(string sessionId) =>
        pendingRuns.Values.Where(r => r.Unsure is not null && r.Task.TargetThreadId == sessionId).OrderBy(r => r.Unsure!.Since).FirstOrDefault()?.Unsure;

    /// <summary>Session id → a text that nobody looks for (a command, a starting message, a message that waits again) and that may still stand in its
    /// prompt. A stop of Reframe keeps it beside the messages (<see cref="HeldMessage.CleanUp"/>).</summary>
    readonly Dictionary<string, UnsureDelivery> leftBehind = [];

    /// <summary>What may be taken out of the thread's prompt before the next text; not while a message is looked for there.</summary>
    UnsureDelivery? LeftBehind(string sessionId)
    {
        // Those of before the start come with the kept messages.
        _ = Held;
        if (UnsureIn(sessionId) is not null || !leftBehind.TryGetValue(sessionId, out var left)) return null;
        if (left.StillOwn(ProcessOf(sessionId), InputGuard.LastUserKey(sessionId))) return left;
        leftBehind.Remove(sessionId);
        return null;
    }

    /// <summary>The tasks' runs that were typed in when the shell last stopped, and are not known to have arrived: their tasks' runs again before
    /// anything is scheduled, so that none is taken beside them (#972). And the watches' wakes that could not be saved with their watch then.</summary>
    internal void RestoreUnsureRuns()
    {
        if (!Held.Exists(m => m.Run is not null)) return;
        while (Held.Find(m => m.Run is not null) is { } message)
        {
            Held.Remove(message);
            var run = WakeRun(message, resume: message.Wake);
            if (!run.Gone) TaskLog($"{run.Task.Id}: its run {(run.Unsure is null ? "of before the restart waits for its thread again" : "typed in before the restart is looked for")}");
        }
        SaveHeld();
    }

    /// <summary>A task's waiting run ends with its task, or with its place in this thread: nothing of it is given or accounted any more.</summary>
    void DropRun(string taskId)
    {
        if (!pendingRuns.Remove(taskId, out var run)) return;
        // It can be waiting for its turn to be typed in, or for its Enter, just now (#972).
        run.Superseded = true;
        if (run.Unsure is { } unsure) leftBehind[run.Task.TargetThreadId] = unsure;
    }

    /// <summary>Whether the run is still to be given, as it, its task and its thread are now (<see cref="PendingRun.IsLive"/>).</summary>
    bool StillWanted(PendingRun run) =>
        run.IsLive(pendingRuns, id => ScheduledTasks.Read(TasksDir, id), id => File.Exists(Path.Combine(TasksDir, id, ScheduledTasks.FileName))) && !StaleReport(run) && !Obsolete(run);

    /// <summary>Takes just this run out of the queue: its task can have another one by now.</summary>
    void Forget(PendingRun run)
    {
        if (pendingRuns.GetValueOrDefault(run.Task.Id) == run) pendingRuns.Remove(run.Task.Id);
    }

    /// <summary>What is known of a text that was typed into the thread changed (its first Enter, a removal that begins, a prompt seen without it):
    /// wherever it is kept, so that a stop of Reframe keeps it as that.</summary>
    void Noted(string sessionId, UnsureDelivery was, UnsureDelivery now)
    {
        foreach (var run in pendingRuns.Values.Where(r => r.Unsure == was && r.Task.TargetThreadId == sessionId)) run.Unsure = now;
        directSends.Noted(sessionId, was, now);
        if (leftBehind.GetValueOrDefault(sessionId) == was) leftBehind[sessionId] = now;
    }

    /// <summary>The thread's prompt was seen empty: no text that stands there later is the one Reframe wrote before.</summary>
    void SeenEmpty(string sessionId)
    {
        leftBehind.Remove(sessionId);
        foreach (var run in pendingRuns.Values.Where(r => r.Unsure is not null && r.Task.TargetThreadId == sessionId)) run.Unsure = run.Unsure! with { Own = false };
    }

    /// <summary>It as a stop of Reframe keeps it: the keys of the user are not known to the next start.</summary>
    UnsureDelivery? AsKept(string sessionId, UnsureDelivery? unsure) => unsure?.After(null, ProcessOf(sessionId), InputGuard.LastUserKey(sessionId));

    /// <summary>The runs that were typed in together.</summary>
    List<PendingRun> RunsOf(string sessionId, UnsureDelivery unsure) => [.. pendingRuns.Values.Where(r => !r.Typing && r.Unsure == unsure && r.Task.TargetThreadId == sessionId)];

    /// <summary>It got its Enter, and nothing told what became of it. Whoever has its record looks for it: the queue, or for a note of Reframe's own
    /// (<paramref name="requeue"/>) <see cref="TypeInAsync"/>. A command, or a new thread's starting message, is not looked for: it does no harm when it
    /// is given again.</summary>
    /// <param name="unsure">Its record, with the time and the process of its first Enter (#997).</param>
    Typed NotKnown(string sessionId, UnsureDelivery unsure, bool requeue)
    {
        var sent = unsure.Text;
        TaskLog($"typing into {sessionId}: it is not known whether the text ({sent.Text.Length} characters) arrived");
        if (!(requeue && sent.NeedsProof) && UnsureIn(sessionId) is null) leftBehind[sessionId] = unsure;
        return Typed.Unsure;
    }

    /// <summary>Looks what became of it: on the thread's screen, then in its conversation.</summary>
    async Task SettleAsync(SessionRecord record, UnsureDelivery unsure)
    {
        var id = record.Id;
        var view = unsure.Client != 0 && ProcessOf(id) == unsure.Client ? await ScreenOfAsync(id) : null;
        var look = view is var (data, rows) ? ClientScreen.Of(data, rows, record.Launch.Provider == "gemini") : (ClientScreen.Look?)null;
        var said = await SaidInAsync(record, unsure.Since);
        // Settled meanwhile, or Reframe stops: it was kept.
        if (Quitting || RunsOf(id, unsure) is not { Count: > 0 } runs) return;
        var now = unsure.After(look, ProcessOf(id), InputGuard.LastUserKey(id));
        foreach (var run in runs) run.Unsure = now;
        switch (now.On(look, said, DateTimeOffset.Now))
        {
            case UnsureDelivery.Verdict.Arrived:
                Arrived(id, now, "delivered, as was seen later");
                break;
            case UnsureDelivery.Verdict.NotSent:
                await BackInQueueAsync(id, now);
                break;
            case UnsureDelivery.Verdict.NotEntered:
                TaskLog($"typing into {id}: the text ({now.Text.Text.Length} characters) got no Enter before the restart; it waits again");
                WaitAgain(id, now);
                if (now.Own) leftBehind[id] = now;
                break;
            case UnsureDelivery.Verdict.Unknown:
                // What stands there now is the user's.
                if (look is { At: Standing.Cropped } or { At: Standing.Prompt, Text.Length: > 0 } && !InputGuard.HasUnsent(id)) InputGuard.Restore(id, InputGuard.UserWrote(id));
                foreach (var run in runs) GiveUp(run);
                break;
        }
    }

    void Arrived(string sessionId, UnsureDelivery unsure, string how)
    {
        var runs = RunsOf(sessionId, unsure);
        if (runs.Any(r => r.Theirs)) TheirsArrived(sessionId, unsure.Since);
        Delivered(sessionId, runs, how);
    }

    /// <summary>It was not sent: taken out of the prompt, it waits for its turn again.</summary>
    async Task BackInQueueAsync(string sessionId, UnsureDelivery unsure)
    {
        using var hold = InputGuard.TakeNow(sessionId, out _);
        if (hold is null || !unsure.StillOwn(ProcessOf(sessionId), InputGuard.LastUserKey(sessionId))
            || ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return;
        var view = connection.CreateView(sessionId);
        try
        {
            await view.OpenAsync();
            var typer = TyperOf(sessionId, view);
            if (!await typer.TakeOutAsync(unsure)) return;
            unsure = typer.Sent!;
            if (!typer.TookOut)
            {
                // Gone since the look: taken late, or cleared.
                SeenEmpty(sessionId);
                return;
            }
        }
        catch (Exception e)
        {
            TaskLog($"typing into {sessionId}: the text that was not sent could not be taken out: {e.Message}");
            return;
        }
        finally
        {
            view.Close();
        }
        userTurns.NotTheirs(sessionId);
        TaskLog($"typing into {sessionId}: the text ({unsure.Text.Text.Length} characters) had not been sent; it waits again");
        WaitAgain(sessionId, unsure);
    }

    void WaitAgain(string sessionId, UnsureDelivery unsure)
    {
        foreach (var run in Enumerable.Reverse(RunsOf(sessionId, unsure)))
        {
            run.WaitsAgain();
            run.WaitingSince = DateTimeOffset.Now;
            DisarmReport(run);
            if (run.File is { } file) DiscardUnsent([file]);
        }
    }

    /// <summary>Nothing told what became of it: whoever sent it decides.</summary>
    void GiveUp(PendingRun run)
    {
        const string Result = "typed in, but it is not known whether it arrived";
        var task = run.Task;
        pendingRuns.Remove(task.Id);
        if (run.Continues) PauseChanged(task.TargetThreadId);
        TaskLog($"{task.Id}: {Result}");
        toasts?.Show(task.TargetThreadId, $"Did it arrive? {task.Name}", "A message was typed in, but the thread did not show that it took it. Look in its conversation.");
        if (run.AskerId is { Length: > 0 } asker && Runs(asker)) _ = TypeIntoAsync(asker, UnsureDelivery.NotKnown(task.Name));
        if (run.Wake is not null) return;
        if (task.IsWait)
        {
            EndWait(task, Result);
            return;
        }
        ScheduledTasks.WriteRuns(TasksDir, task.Id, ScheduledTasks.ReadRuns(TasksDir, task.Id) with { LastResult = Result, LastResultAt = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
        TasksChanged?.Invoke();
        WakeForLater(run);
    }

    /// <summary>What the thread's conversation holds of its user's messages since then.</summary>
    async Task<List<(string Text, DateTimeOffset At)>> SaidInAsync(SessionRecord record, DateTimeOffset since)
    {
        var (conversation, gemini) = (record.ClaudeSessionId, record.Launch.Provider == "gemini");
        try
        {
            return await System.Threading.Tasks.Task.Run(() => (gemini ? Antigravity.TranscriptFile(conversation) : FindTranscript(conversation)) is { } file
                ? UnsureDelivery.SaidIn(ReadBackTo(file, TranscriptHistory.Length(file), since)) : []);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"typing into {record.Id}: its conversation could not be read: {e.Message}");
            return [];
        }
    }

    /// <summary>The end of a conversation, read further back as long as that part starts after <paramref name="since"/>.</summary>
    static TranscriptModel ReadBackTo(string file, long length, DateTimeOffset since)
    {
        const long Some = 4 * 1024 * 1024, Most = 64 * 1024 * 1024;
        using var stream = TranscriptHistory.Open(file);
        for (var size = Some; ; size *= 2)
        {
            var from = TranscriptReader.LineStart(stream, length - size);
            var model = new TranscriptModel();
            model.Append(TranscriptReader.ReadRange(file, from, length));
            if (from == 0 || size >= Most || model.Items.FirstOrDefault(i => i.Timestamp is not null)?.Timestamp is { } first
                && DateTimeOffset.TryParse(first, System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.AssumeUniversal, out var at) && at < since) return model;
        }
    }
}
