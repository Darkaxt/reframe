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

    /// <summary>The runs that were typed in together.</summary>
    List<PendingRun> RunsOf(string sessionId, UnsureDelivery unsure) => [.. pendingRuns.Values.Where(r => !r.Typing && r.Unsure == unsure && r.Task.TargetThreadId == sessionId)];

    /// <summary>It got its Enter, and nothing told what became of it. A note of Reframe's own (<paramref name="requeue"/>) is looked for in the
    /// thread's queue; a command, or a new thread's starting message, is not: it does no harm when it is given again.</summary>
    Typed NotKnown(string sessionId, SentText sent, bool requeue)
    {
        TaskLog($"typing into {sessionId}: it is not known whether the text ({sent.Text.Length} characters) arrived");
        if (requeue && !sent.Text.StartsWith('/') && sent.Text != Starting && State.Sessions.TryGetValue(sessionId, out var record))
        {
            var now = DateTimeOffset.Now;
            WakeRun(new HeldMessage(sessionId, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), "", "Reframe", sent.Text, now.ToUnixTimeMilliseconds(), KeptSince: now.ToUnixTimeMilliseconds())
                .With(new UnsureDelivery(sent, now, ProcessOf(sessionId))), resume: false);
        }
        return Typed.Unsure;
    }

    /// <summary>What is being typed into the thread got its Enter: a stop of Reframe keeps it as that.</summary>
    void NoteEntered(string sessionId)
    {
        var now = DateTimeOffset.Now;
        foreach (var run in pendingRuns.Values.Where(r => r.Typing && r.Unsure is not null && r.Task.TargetThreadId == sessionId)) run.Unsure = run.Unsure! with { Since = now, Entered = true };
        if (firstPrompts.GetValueOrDefault(sessionId) is { Typed: { } typed } brief) brief.Typed = typed with { Since = now, Entered = true };
    }

    /// <summary>Looks what became of it: on the thread's screen, then in its conversation.</summary>
    async Task SettleAsync(SessionRecord record, UnsureDelivery unsure)
    {
        var id = record.Id;
        var view = default((string Data, int Rows)?);
        if (unsure.Client != 0 && ProcessOf(id) == unsure.Client) view = await ScreenOfAsync(id);
        var look = view is var (data, rows) ? ClientScreen.Of(data, rows, record.Launch.Provider == "gemini") : (ClientScreen.Look?)null;
        var verdict = unsure.On(look, [], DateTimeOffset.Now);
        if (verdict != UnsureDelivery.Verdict.Arrived) verdict = unsure.On(look, await SaidInAsync(record, unsure.Since), DateTimeOffset.Now);
        // Settled meanwhile, or Reframe stops: it was kept.
        if (Quitting || RunsOf(id, unsure).Count == 0) return;
        switch (verdict)
        {
            case UnsureDelivery.Verdict.Arrived:
                Arrived(id, unsure, "delivered, as was seen later");
                break;
            case UnsureDelivery.Verdict.NotSent:
                await BackInQueueAsync(id, unsure);
                break;
            case UnsureDelivery.Verdict.Unknown:
                foreach (var run in RunsOf(id, unsure)) GiveUp(run);
                break;
        }
    }

    void Arrived(string sessionId, UnsureDelivery unsure, string how) => Delivered(sessionId, RunsOf(sessionId, unsure), how);

    /// <summary>It was not sent: taken out of the prompt, it waits for its turn again.</summary>
    async Task BackInQueueAsync(string sessionId, UnsureDelivery unsure)
    {
        using var hold = InputGuard.TakeNow(sessionId, out _);
        if (hold is null || ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return;
        var view = connection.CreateView(sessionId);
        try
        {
            await view.OpenAsync();
            var typer = TyperOf(sessionId, view);
            var clean = await typer.TakeOutAsync(unsure.Text);
            NoteLimit(sessionId, typer);
            if (!clean) return;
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
        TaskLog($"typing into {sessionId}: the text ({unsure.Text.Text.Length} characters) had not been sent; it waits again");
        foreach (var run in Enumerable.Reverse(RunsOf(sessionId, unsure)))
        {
            run.Unsure = null;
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
        TaskLog($"{task.Id}: {Result}");
        toasts?.Show(task.TargetThreadId, $"Did it arrive? {task.Name}", "A message was typed in, but the thread did not show that it took it. Look in its conversation.");
        if (run.AskerId is { Length: > 0 } asker && Runs(asker)) _ = TypeIntoAsync(asker, UnsureDelivery.NotKnown(task.Name));
        if (run.Wake is not null) return;
        ScheduledTasks.WriteRuns(TasksDir, task.Id, ScheduledTasks.ReadRuns(TasksDir, task.Id) with { LastResult = Result, LastResultAt = DateTimeOffset.Now.ToUnixTimeMilliseconds() });
        TasksChanged?.Invoke();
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
