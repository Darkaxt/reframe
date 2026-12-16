using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The top bar's messages to running threads (Broadcast): typed into each thread as NotifyAsync types a
/// warning's note, with Ctrl+B first for a busy one. Pause marks the threads paused (SessionRecord.PausedAt, kept across
/// restarts): until Continue, or until the user sends a prompt in the thread, the messages for it (message_thread, held
/// messages, reports, Reframe's own notices) wait in its queue and its scheduled tasks, watches and goal wait. Continue
/// goes first in every paused thread's queue, and the rest follows.</summary>
sealed partial class ShellController
{
    bool Paused(string sessionId) => State.Sessions.TryGetValue(sessionId, out var record) && record.PausedAt is not null;

    void SetPaused(string sessionId, bool paused, string why)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record) || (record.PausedAt is not null) == paused) return;
        record.PausedAt = paused ? DateTimeOffset.Now.ToUnixTimeMilliseconds() : null;
        TaskLog($"broadcast: {sessionId} {(paused ? "paused" : "no longer paused")} ({why})");
        SaveSoon();
        // A new Gemini thread's first prompt that came due while it was paused.
        if (!paused && firstPrompts.TryGetValue(sessionId, out var first) && first.HeldByPause) _ = GiveFirstPromptAsync(sessionId);
    }

    bool releasingOnSend;

    /// <summary>A prompt the user sends in a paused thread (Enter in its tile, or the chat view's own connection)
    /// releases it at once, before anything else (a reload, a rename) can lose the signal.</summary>
    void ReleaseOnUserSend()
    {
        if (releasingOnSend) return;
        releasingOnSend = true;
        InputGuard.Sent += id => System.Windows.Application.Current?.Dispatcher.InvokeAsync(() =>
        {
            if (Writable) SetPaused(id, false, "the user sent a prompt in it");
        });
    }

    /// <summary>The threads the message would go to: those of <paramref name="scope"/> (null: every session).</summary>
    public List<Broadcast.Target> BroadcastTargets(string kind, IEnumerable<string>? scope)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return [];
        var sessions = (scope ?? State.Sessions.Keys).Where(State.Sessions.ContainsKey).ToList();
        var paused = sessions.Where(Paused).ToHashSet();
        return Broadcast.Targets(kind, sessions, id => Runs(id) ? StatusOf(id) : "ended", paused);
    }

    /// <summary>Types <paramref name="text"/> into each target (Continue: queued first for each); the number of
    /// threads it reached.</summary>
    public async Task<int> BroadcastAsync(string kind, string text, IReadOnlyList<Broadcast.Target> targets)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return 0;
        if (kind == Broadcast.Continue)
        {
            foreach (var target in targets)
            {
                SetPaused(target.SessionId, false, "Continue");
                if (!target.Quiet) Continue(target.SessionId, text);
            }
            System.Diagnostics.Trace.WriteLine($"broadcast: continue for {targets.Count} threads");
            return targets.Count;
        }
        // Every target is paused before anything is typed: the pause holds whether or not its request goes in.
        if (kind == Broadcast.Pause)
            foreach (var target in targets) SetPaused(target.SessionId, true, "Pause");
        var typed = targets.Where(t => !t.Quiet).ToList();
        var sent = await Task.WhenAll(typed.Select(target => TypeIntoAsync(target.SessionId, text, target.Interrupt, queued: false)));
        var reached = sent.Count(s => s);
        System.Diagnostics.Trace.WriteLine($"broadcast: {kind} sent to {reached} of {typed.Count} threads{(kind == Broadcast.Pause ? $", {targets.Count - typed.Count} more only marked paused" : "")}");
        return reached + (kind == Broadcast.Pause ? targets.Count - typed.Count : 0);
    }

    /// <summary>Continue for one thread no longer paused: first in its queue, ahead of what waited for it, and delivered
    /// as the queue is (once the thread can take it: not into a question, a busy Gemini thread or the user's draft,
    /// one writer at a time), the rest following in the same batch.</summary>
    void Continue(string sessionId, string text)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record)) return;
        var now = DateTimeOffset.Now;
        var first = pendingRuns.Values.Where(r => r.Task.TargetThreadId == sessionId).Select(r => r.Order)
            .Concat(Held.Where(m => m.TargetId == sessionId).Select(m => DateTimeOffset.FromUnixTimeMilliseconds(m.HeldAt)))
            .DefaultIfEmpty(now).Min();
        var run = QueueNotice(record, text, "Continue", first < now ? first - TimeSpan.FromMilliseconds(1) : now);
        _ = AdvanceAsync(run);
    }

    /// <summary>Reframe's own message for a thread, delivered as a wake-up is (in its queue by <paramref name="order"/>,
    /// default now; kept over a restart; held if the thread has ended), instead of typed in now.</summary>
    PendingRun QueueNotice(SessionRecord record, string text, string why, DateTimeOffset? order = null)
    {
        var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        var at = (order ?? DateTimeOffset.Now).ToUnixTimeMilliseconds();
        var run = WakeRun(new HeldMessage(record.Id, name, "", "Reframe", text, at), resume: false);
        TaskLog($"{run.Task.Id}: {why}: a notice of {text.Length} characters for {record.Id} waits in its queue");
        return run;
    }

    /// <summary>Whether a queued message for a paused thread is held back (<see cref="TypeInAsync"/>): null to type it.</summary>
    Typed? HeldBack(string sessionId, string text, bool requeue)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record) || record.PausedAt is null) return null;
        // A new Gemini thread's starting message: its handshake finishes; its first prompt then waits.
        if (text == Starting && firstPrompts.ContainsKey(sessionId)) return null;
        // A goal would send it back to work: not given now (SyncGoals gives it once the thread continues).
        if (text.StartsWith("/goal", StringComparison.Ordinal)) return Typed.No;
        if (text.StartsWith('/')) return null;
        if (requeue) QueueNotice(record, text, "paused");
        return Typed.Held;
    }
}
