using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What waits for a thread and is not typed in (#1120): its sender hears of it, and the log says at what screen its client stands.</summary>
sealed partial class ShellController
{
    readonly ScreenLog screensLogged = new();

    /// <summary>What a client shows instead of its prompt, in the log.</summary>
    void LogScreen(string sessionId, IReadOnlyList<string>? screen)
    {
        if (screen is null || !screensLogged.IsNew(sessionId, screen)) return;
        foreach (var line in screen) TaskLog($"{sessionId}: {line}");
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
        return new(at.Why.Replace("a text of yours", "a text of the user's"), MessageWaits.NotAtPrompt(at.Notified));
    }

    string SignInWhy(SessionRecord record) => (record.Launch.Provider ?? "chatgpt") == "gemini" ? "Gemini is not signed in"
        : proxy.State == Core.ProxyState.Up ? "ChatGPT is not signed in" : "the proxy does not answer";
}
