using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The top bar's messages to running threads (Broadcast): typed into each thread as NotifyAsync types a
/// warning's note, with Ctrl+B first for a busy one. Pause marks the threads paused (SessionRecord.PausedAt, kept across
/// restarts): until Continue, or until the user sends a prompt in the thread, the messages for it (message_thread, held
/// messages, reports, Reframe's own notices) wait in its queue and its scheduled tasks and watches do not run. Continue
/// tells every paused thread to go on, then the queue follows.</summary>
sealed partial class ShellController
{
    bool Paused(string sessionId) => State.Sessions.TryGetValue(sessionId, out var record) && record.PausedAt is not null;

    void SetPaused(string sessionId, bool paused, string why)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record) || (record.PausedAt is not null) == paused) return;
        record.PausedAt = paused ? DateTimeOffset.Now.ToUnixTimeMilliseconds() : null;
        TaskLog($"broadcast: {sessionId} {(paused ? "paused" : "no longer paused")} ({why})");
        SaveSoon();
    }

    /// <summary>The threads the message would go to: those of <paramref name="scope"/> (null: every session).</summary>
    public List<Broadcast.Target> BroadcastTargets(string kind, IEnumerable<string>? scope)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return [];
        var sessions = (scope ?? State.Sessions.Keys).Where(State.Sessions.ContainsKey).ToList();
        var paused = sessions.Where(Paused).ToHashSet();
        return Broadcast.Targets(kind, sessions, id => Runs(id) ? StatusOf(id) : "ended", paused);
    }

    /// <summary>Types <paramref name="text"/> into each target; the number of threads it reached.</summary>
    public async Task<int> BroadcastAsync(string kind, string text, IReadOnlyList<Broadcast.Target> targets)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return 0;
        if (kind == Broadcast.Continue)
        {
            // Unmarked first: the Continue below and the queue after it are no longer held back.
            foreach (var target in targets) SetPaused(target.SessionId, false, "Continue");
            var continued = await Task.WhenAll(targets.Select(target => ContinueAsync(target, text)));
            System.Diagnostics.Trace.WriteLine($"broadcast: continue sent to {continued.Count(c => c)} of {targets.Count} threads");
            return targets.Count;
        }
        if (kind == Broadcast.Pause)
            foreach (var target in targets.Where(t => t.Quiet)) SetPaused(target.SessionId, true, "Pause");
        var typed = targets.Where(t => !t.Quiet).ToList();
        var sent = await Task.WhenAll(typed.Select(target => TypeIntoAsync(target.SessionId, text, target.Interrupt, queued: false)));
        for (var i = 0; i < typed.Count; i++)
            if (sent[i] && kind == Broadcast.Pause) SetPaused(typed[i].SessionId, true, "Pause");
        var reached = sent.Count(s => s);
        System.Diagnostics.Trace.WriteLine($"broadcast: {kind} sent to {reached} of {typed.Count} threads{(kind == Broadcast.Pause ? $", {targets.Count - typed.Count} more only marked paused" : "")}");
        return reached + (kind == Broadcast.Pause ? targets.Count - typed.Count : 0);
    }

    /// <summary>Continue for one thread, already unmarked: typed in now when the thread can take it, else queued for when
    /// it can (a thread asking a question, starting, or a busy Gemini thread). An ended thread gets nothing: it was not
    /// at work, and the messages kept for it follow their own rules (a wake-up starts it).</summary>
    async Task<bool> ContinueAsync(Broadcast.Target target, string text)
    {
        if (target.Quiet || !State.Sessions.TryGetValue(target.SessionId, out var record)) return false;
        var status = StatusOf(target.SessionId);
        if (status is "idle" or "scheduled" or "background" || status == "busy" && record.Launch.Provider != "gemini")
            return await TypeIntoAsync(target.SessionId, text, queued: false);
        QueueNotice(record, text, "Continue");
        return true;
    }

    /// <summary>Reframe's own message for a thread, delivered as a wake-up is (oldest first, after the thread's other
    /// waiting messages, kept over a restart, held if the thread has ended), instead of typed in now.</summary>
    void QueueNotice(SessionRecord record, string text, string why)
    {
        var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        var run = WakeRun(new HeldMessage(record.Id, name, "", "Reframe", text, DateTimeOffset.Now.ToUnixTimeMilliseconds()), resume: false);
        TaskLog($"{run.Task.Id}: {why}: a notice of {text.Length} characters for {record.Id} waits in its queue");
    }

    /// <summary>At each tick: a paused thread the user sent a prompt in (in its tile or the chat view) is no longer
    /// paused; its queue follows.</summary>
    void ReleasePausedByUser()
    {
        foreach (var record in State.Sessions.Values.Where(r => r.PausedAt is not null).ToList())
            if (InputGuard.LastSent(record.Id) is { } sent && sent.ToUnixTimeMilliseconds() > record.PausedAt)
                SetPaused(record.Id, false, "the user sent a prompt in it");
    }
}
