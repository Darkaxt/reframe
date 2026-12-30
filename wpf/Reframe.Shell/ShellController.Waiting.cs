using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What waits for a thread and is not typed in (#1120): its sender hears of it, the log says at what screen its client stands, and what waits
/// for a thread that is ended on purpose goes back.</summary>
sealed partial class ShellController
{
    readonly ScreenLog screensLogged = new();

    /// <summary>What a client shows instead of its prompt, in the log.</summary>
    void LogScreen(string sessionId, IReadOnlyList<string>? screen)
    {
        if (screen is null || !screensLogged.IsNew(sessionId, screen)) return;
        TaskLog($"{sessionId}: its client shows another screen than its prompt{(screen.Count == 0 ? "; none of its rows is certain not to be the user's" : ":")}");
        foreach (var row in screen) TaskLog($"{sessionId}: | {row}");
    }

    /// <summary>At each tick, for each thread that something waits for: the senders are told what holds it.</summary>
    internal void TickWaiting(DateTimeOffset now)
    {
        foreach (var id in pendingRuns.Values.Select(r => r.Task.TargetThreadId).Distinct().ToList())
        {
            if (!State.Sessions.TryGetValue(id, out var record)) continue;
            var waiting = pendingRuns.Values.Where(r => r is { Superseded: false, Typing: false, Unsure: null, Task.NewChat: false } && r.Task.TargetThreadId == id).ToList();
            var reason = WhyWaits(record);
            foreach (var (sender, messages) in MessageWaits.NoticesDue(waiting, reason, now, Runs))
                _ = TellWaitsAsync(sender, messages, MessageWaits.Notice(messages, reason!, now));
        }
    }

    async Task TellWaitsAsync(string sender, List<PendingRun> messages, string text)
    {
        foreach (var run in messages) run.Told = true;
        TaskLog($"wake: {sender} is told of {messages.Count} message(s) that wait for {messages[0].Task.TargetThreadId}");
        if (await TypeIntoAsync(sender, text) || stopKept) return;
        // It ended just now.
        foreach (var run in messages) run.Told = false;
    }

    /// <summary>What holds the messages for a thread; null when nothing does, or it is only at work.</summary>
    WaitReason? WhyWaits(SessionRecord record)
    {
        var id = record.Id;
        if (record.PausedAt is not null) return new("the user paused the thread", "Reframe delivers once the user continues it.");
        if (LimitedUntil(id) is { } until)
            return new($"its provider's usage limit is reached until {until.LocalDateTime.ToString("ddd HH:mm", System.Globalization.CultureInfo.InvariantCulture)}", "Reframe delivers after that.");
        if (SignInBlocks(record)) return new(SignInWhy(record), "Reframe delivers once that is over; only the user can sign in.");
        if (!Runs(id)) return null;
        if (InputGuard.HasUnsent(id)) return new("its prompt holds a text that the user has not sent", "Reframe delivers once the user has sent or cleared that.");
        if (StatusOf(id) == "waiting") return new("the thread asks a question or for a permission", "Reframe delivers once that is answered.");
        if (!elsewhere.TryGetValue(id, out var at) || !CanTypeInNow(record)) return null;
        return at.OtherScreen ? new(at.Why, MessageWaits.FreeIt)
            : new(at.Why.Replace("a text of yours", "a text of the user's"), "Reframe looks again every minute, and delivers once its prompt is free.");
    }

    string SignInWhy(SessionRecord record) => (record.Launch.Provider ?? "chatgpt") == "gemini" ? "Gemini is not signed in"
        : proxy.State == Core.ProxyState.Up ? "ChatGPT is not signed in" : "the proxy does not answer";

    /// <summary>A running thread was ended on purpose: what waits for it goes back to whoever sent it.</summary>
    /// <param name="by">The thread that ended it, or "" for the user.</param>
    void EndedWhileWaiting(string sessionId, string by)
    {
        foreach (var run in pendingRuns.Values.Where(r => r is { Superseded: false, Task.NewChat: false } && r.Task.TargetThreadId == sessionId).ToList())
        {
            run.EndedBy = by;
            // One being typed in just now follows once that has ended, one that may have arrived once that is known.
            if (!run.Busy && run.Unsure is null) CameBack(run);
        }
    }

    /// <summary>Whether the run goes no further, as its thread was ended on purpose while it waited; that the thread runs again by now, or that Reframe was
    /// restarted, does not undo it (#1136). Its sender is told; when that has ended too, the message is kept for the thread's next start, and
    /// does not cause one. Without a sender it goes on as for any ended thread: a task's run resumes it, once.</summary>
    internal bool CameBack(PendingRun run)
    {
        if (run.EndedBy is not { } by) return false;
        run.EndedBy = null;
        if (run.Sender is null && (run.HoldIfEnded is not null || run.ResumedAt is null)) return false;
        if (run.Sender is { } sender && !Runs(sender))
        {
            // One that a stop of Reframe has kept is not kept twice.
            if (pendingRuns.GetValueOrDefault(run.Task.Id) != run) return true;
            pendingRuns.Remove(run.Task.Id);
            Hold(run.Keep(DateTimeOffset.Now) with { Wake = false });
            return true;
        }
        var who = by == "" ? "the user" : by == run.Sender ? "you" : State.Sessions.TryGetValue(by, out var closer) ? $"the thread \"{StateValues.SessionLabel(closer.Name, closer.ClaudeName, closer.Cwd)}\"" : "Reframe";
        Finish(run, false, $"{who} ended the thread while it waited");
        return true;
    }
}
