using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The top bar's messages to running threads (Broadcast): typed into each thread as NotifyAsync types a
/// warning's note, with Ctrl+B first for a busy one. Pause marks the threads paused (SessionRecord.PausedAt, kept across
/// restarts): until Continue is typed in, or until the user sends a prompt in the thread, the messages for it
/// (message_thread, held messages, reports, Reframe's own notices) wait in its queue and its scheduled tasks, watches and
/// goal wait. Continue goes first in every paused thread's queue, the rest following it.</summary>
sealed partial class ShellController
{
    bool Paused(string sessionId) => State.Sessions.TryGetValue(sessionId, out var record) && record.PausedAt is not null;

    /// <summary>Marks or unmarks the thread. Any change but Continue's own delivery (<paramref name="continued"/>) drops a
    /// Continue still waiting for it: a new Pause, or the user's own prompt, supersedes it.</summary>
    internal void SetPaused(string sessionId, bool paused, string why, bool continued = false)
    {
        maybeSentAt.Remove(sessionId);
        maybeSentTurns.Remove(sessionId);
        if (!continued) DropContinue(sessionId, why);
        if (!State.Sessions.TryGetValue(sessionId, out var record) || (record.PausedAt is not null) == paused) return;
        record.PausedAt = paused ? DateTimeOffset.Now.ToUnixTimeMilliseconds() : null;
        TaskLog($"broadcast: {sessionId} {(paused ? "paused" : "no longer paused")} ({why})");
        SaveSoon();
        PauseRecorded(sessionId, paused, continued);
        if (paused) return;
        // Time paused does not count toward the 12 hours a run waits for its thread, or the time a resumed thread has to
        // start: their clocks start again now (their order is kept).
        var released = DateTimeOffset.Now;
        foreach (var waiting in pendingRuns.Values.Where(r => r.Task.TargetThreadId == sessionId))
        {
            waiting.WaitingSince = released;
            if (waiting.ResumedAt is not null) waiting.ResumedAt = released;
        }
        // Nor toward the 14 days its held messages are kept.
        var now = released.ToUnixTimeMilliseconds();
        var restamped = false;
        for (var i = 0; i < Held.Count; i++)
            if (Held[i].TargetId == sessionId)
            {
                Held[i] = Held[i] with { KeptSince = now };
                restamped = true;
            }
        if (restamped) SaveHeld();
    }

    /// <summary>Drops the Continue waiting for the thread, queued or kept: one being typed in is superseded (not written,
    /// or if already written, it no longer unmarks the thread).</summary>
    void DropContinue(string sessionId, string why)
    {
        if (ContinueWaits(sessionId)) PauseChanged(sessionId);
        foreach (var waiting in pendingRuns.Values.Where(r => r.Continues && r.Task.TargetThreadId == sessionId).ToList())
        {
            waiting.Superseded = true;
            if (!waiting.Busy) pendingRuns.Remove(waiting.Task.Id);
            TaskLog($"{waiting.Task.Id}: Continue for {sessionId} dropped ({why})");
        }
        if (DropHeld(HeldMessage.Dropped(sessionId, continues: true, DateTimeOffset.Now))) TaskLog($"held Continue for {sessionId} dropped ({why})");
    }

    bool ContinueWaits(string sessionId) =>
        pendingRuns.Values.Any(r => r.Continues && !r.Superseded && r.Task.TargetThreadId == sessionId)
        || Held.Any(m => m.Continues && m.TargetId == sessionId);

    bool releasingOnSend;

    /// <summary>A prompt the user sends in a paused thread (Enter in its tile, or the chat view's own connection)
    /// releases it at once, before anything else (a reload, a rename) can lose the signal.</summary>
    void ReleaseOnUserSend()
    {
        if (releasingOnSend) return;
        releasingOnSend = true;
        InputGuard.Wrote += id => System.Windows.Application.Current?.Dispatcher.InvokeAsync(() => TakenOver(id, "the user wrote in its terminal"));
        InputGuard.Sent += id => System.Windows.Application.Current?.Dispatcher.InvokeAsync(() =>
        {
            TakenOver(id, "the user sent a prompt in it");
            // One that asks something was answered, not prompted.
            if (StatusOf(id) != "waiting") userTurns.Entered(id, DateTimeOffset.Now);
            if (Writable && StatusOf(id) != "waiting") SetPaused(id, false, "the user sent a prompt in it");
        });
        // A thread at work queues what it is sent, so its status tells nothing: the user is taken to steer it.
        InputGuard.MaybeSent += id => System.Windows.Application.Current?.Dispatcher.InvokeAsync(() =>
        {
            TakenOver(id, "the user pressed Enter in it after other keys");
            if (StatusOf(id) != "waiting") userTurns.Entered(id, DateTimeOffset.Now);
            if (!Writable || !Paused(id)) return;
            var status = StatusOf(id);
            if (status == "busy") SetPaused(id, false, "the user sent a prompt in it");
            else if (status != "waiting") maybeSentAt[id] = DateTimeOffset.Now;
        });
    }

    /// <summary>When the user pressed Enter in each paused thread that was not at work, after keys that do not tell whether
    /// something was sent: a turn that starts within <see cref="MaybeSentTurn"/> is theirs when its prompt is
    /// (<see cref="PromptSubmitted"/>).</summary>
    readonly Dictionary<string, DateTimeOffset> maybeSentAt = [];
    static readonly TimeSpan MaybeSentTurn = TimeSpan.FromSeconds(10);

    /// <summary>The paused threads where such a turn started, with the wake-up each waited on then: its prompt is still to come.</summary>
    readonly Dictionary<string, Wakeup?> maybeSentTurns = [];

    void PauseStatusChanged(string sessionId)
    {
        var status = StatusOf(sessionId);
        if (status == "busy" && IsGemini(sessionId) && userTurns.Worked(sessionId, DateTimeOffset.Now)) UserSent(sessionId);
        if (status == "waiting") maybeSentAt.Remove(sessionId);
        if (status != "busy") maybeSentTurns.Remove(sessionId);
        else if (maybeSentAt.Remove(sessionId, out var at) && DateTimeOffset.Now - at < MaybeSentTurn) maybeSentTurns[sessionId] = wakeups.GetValueOrDefault(sessionId);
    }

    /// <summary>The thread's client took a prompt (the host tells the busy status first): the user's own ends the pause, a job of the
    /// thread's, its wake-up or a message of Reframe's does not.</summary>
    void PromptSubmitted(string? sessionId, string? prompt)
    {
        if (sessionId is null) return;
        ClientTook(sessionId, prompt);
        if (userTurns.Submitted(sessionId, prompt, wakeups.GetValueOrDefault(sessionId), DateTimeOffset.Now)) UserSent(sessionId);
        if ( !Writable || !maybeSentTurns.TryGetValue(sessionId, out var wake)) return;
        if (SubmittedPrompt.IsUsers(prompt, wake, DateTimeOffset.Now)) SetPaused(sessionId, false, "the user sent a prompt in it");
    }

    /// <summary>The threads the message would go to: those of <paramref name="scope"/> (null: every session).</summary>
    public List<Broadcast.Target> BroadcastTargets(string kind, IEnumerable<string>? scope)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return [];
        var sessions = (scope ?? State.Sessions.Keys).Where(State.Sessions.ContainsKey).ToList();
        // A paused thread whose Continue still waits, or can be among what is not read yet, counts as running for a new Pause, which drops that Continue.
        var paused = sessions.Where(id => Paused(id) && !(kind == Broadcast.Pause && (ContinueWaits(id) || keptLocked is not null))).ToHashSet();
        return Broadcast.Targets(kind, sessions, id => Runs(id) ? StatusOf(id) : "ended", paused);
    }

    /// <summary>Types <paramref name="text"/> into each target whose prompt is free (Continue: queued first for each). One
    /// whose prompt holds the user's text gets it as any other message, once that is sent or cleared; Pause only
    /// marks and interrupts it.</summary>
    public async Task BroadcastAsync(string kind, string text, IReadOnlyList<Broadcast.Target> targets)
    {
        if (Connection is not { IsOpen: true, IsObserver: false }) return;
        if (kind == Broadcast.Continue)
        {
            ContinuePressed();
            foreach (var target in targets)
                // An ended thread is only unmarked; a running one stays paused until its Continue is typed in.
                if (target.Quiet)
                {
                    SetPaused(target.SessionId, false, "Continue");
                    LetGoOn(target.SessionId);
                }
                else Continue(target.SessionId, text);
            System.Diagnostics.Trace.WriteLine($"broadcast: continue for {targets.Count} threads");
            return;
        }
        // Every target is paused before anything is typed: the pause holds whether or not its request goes in.
        if (kind == Broadcast.Pause)
            foreach (var target in targets) SetPaused(target.SessionId, true, "Pause");
        var typed = targets.Where(t => !t.Quiet).ToList();
        var given = await Task.WhenAll(typed.Select(target => BroadcastToAsync(kind, text, target)));
        var waits = given.Count(g => g is Typed.Held or Typed.Unsure);
        var result = Broadcast.Result(kind, given.Count(g => g == Typed.Yes), typed.Count, waits);
        System.Diagnostics.Trace.WriteLine($"broadcast: {result}{(kind == Broadcast.Pause ? $", {targets.Count - typed.Count} more only marked paused" : "")}");
        if (waits > 0) SetStatus($"{Status} ({result})");
    }

    async Task<Typed> BroadcastToAsync(string kind, string text, Broadcast.Target target)
    {
        var id = target.SessionId;
        // It is kept from here on, as its prompt may have to be looked at first (#1018). Not the pause request, which is no use later.
        var send = kind == Broadcast.Pause ? null : Direct(id, text, theirs: kind == Broadcast.Custom);
        var typed = Runs(id) ? Typed.Held : Typed.No;
        try
        {
            return typed = await BroadcastToAsync(kind, text, target, send);
        }
        finally
        {
            // Unless the typing has ended it.
            EndDirect(send, typed);
        }
    }

    async Task<Typed> BroadcastToAsync(string kind, string text, Broadcast.Target target, DirectSend? send)
    {
        var id = target.SessionId;
        // The user's own words: a scheduled run's thread is theirs from now on.
        void Mine()
        {
            if (kind == Broadcast.Custom) TakenOver(id, "the user sent it a message of their own");
        }
        var (hold, why) = await TakePromptAsync(id);
        // A pause request is no use later: it waits a little for the message being typed in.
        for (var tries = 0; kind == Broadcast.Pause && why == InputGuard.Blocked.Busy && tries < 120; tries++)
        {
            await Task.Delay(250);
            (hold, why) = await TakePromptAsync(id);
        }
        using (hold)
        {
            if (hold is not null)
            {
                // A pause request that may not have arrived is no use later either. Anything else that has to wait is in the thread's queue by now.
                var typed = await TypeInAsync(id, text, target.Interrupt, taken: hold, requeue: kind != Broadcast.Pause, pauses: kind == Broadcast.Pause, theirs: kind == Broadcast.Custom,
                    writing: _ => Mine(), ready: () => Broadcast.Takes(StatusOf(id)), wanted: () => kind != Broadcast.Pause || Paused(id), send: send);
                if (typed == Typed.Held) Mine();
                return typed;
            }
        }
        if (kind == Broadcast.Pause)
        {
            if (target.Interrupt && Paused(id) && StatusOf(id) == "busy") await InterruptAsync(id);
            return Typed.Held;
        }
        if (!Runs(id) || !State.Sessions.ContainsKey(id)) return Typed.No;
        Mine();
        TaskLog($"broadcast: {id}: {(why == InputGuard.Blocked.Unsent ? "the user is writing in its thread" : "its thread takes nothing now")}");
        return Typed.Held;
    }

    /// <summary>Ctrl+B alone: the command the thread runs goes to the background, and its prompt keeps the user's text.</summary>
    async Task InterruptAsync(string sessionId)
    {
        if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return;
        var view = connection.CreateView(sessionId);
        try
        {
            await view.OpenAsync();
            await view.InputAsync(Broadcast.Background);
        }
        catch (Exception e)
        {
            TaskLog($"broadcast: {sessionId} was not interrupted: {e.Message}");
        }
        finally
        {
            view.Close();
        }
    }

    /// <summary>Continue for one running paused thread: first in its queue, ahead of what waited for it (its held messages
    /// are queued now too), and delivered as the queue is (once the thread can take it: not into a question, a busy
    /// Gemini thread or the user's draft), the rest following in the same batch. The thread stays paused until it is
    /// typed in, so nothing else (a goal, a notice) goes in before it.</summary>
    internal void Continue(string sessionId, string text)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record)) return;
        DropContinue(sessionId, "a new Continue replaces it");
        var rest = Held.ToList();
        var kept = HeldMessages.TakeFor(rest, sessionId);
        if (kept.Count > 0 && KeepOnly(rest))
            foreach (var message in kept) WakeRun(message, resume: message.Wake);
        var now = DateTimeOffset.Now;
        // Also before what is still kept, a first prompt that is still to come, and what is not known yet.
        var first = keptLocked is not null || AwaitsFirstPrompt(sessionId) ? DateTimeOffset.UnixEpoch : pendingRuns.Values.Where(r => r.Task.TargetThreadId == sessionId).Select(r => r.Order)
            .Concat(Held.Where(m => m.TargetId == sessionId).Select(m => DateTimeOffset.FromUnixTimeMilliseconds(m.HeldAt))).DefaultIfEmpty(now).Min();
        var run = QueueNotice(record, text, "Continue", first < now ? first - TimeSpan.FromMilliseconds(1) : now, theirs: true);
        run.Continues = true;
        PauseChanged(sessionId);
        _ = AdvanceAsync(run);
    }

    /// <summary>Reframe's own message for a thread, delivered as a wake-up is (in its queue by <paramref name="order"/>,
    /// default now; kept over a restart; held if the thread has ended), instead of typed in now.</summary>
    PendingRun QueueNotice(SessionRecord record, string text, string why, DateTimeOffset? order = null, bool theirs = false)
    {
        var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        var at = order?.ToUnixTimeMilliseconds() ?? now;
        var run = WakeRun(new HeldMessage(record.Id, name, "", "Reframe", text, at, KeptSince: now, Theirs: theirs), resume: false);
        TaskLog($"{run.Task.Id}: {why}: a notice of {text.Length} characters for {record.Id} waits in its queue");
        return run;
    }

    /// <summary>What becomes of a text that its thread's pause holds back (<see cref="TypeInAsync"/>): null to type it. A goal is not given now (SyncGoals
    /// gives it once the thread continues), anything else waits. Nor does anything but the user's own words go in before the kept messages.</summary>
    Typed? HeldBack(string sessionId, string text, bool exempt, bool theirs) =>
        PauseHolds(sessionId, text, exempt) ? new SentText(text).IsCommand ? Typed.No : Typed.Held
        : !exempt && !theirs && new SentText(text).NeedsProof && KeptPending && Runs(sessionId) ? Typed.Held : null;

    /// <summary><see cref="SendCheck.HeldByPause"/>, as the thread is now.</summary>
    bool PauseHolds(string sessionId, string text, bool exempt = false) =>
        SendCheck.HeldByPause(new SentText(text), Paused(sessionId), exempt, starts: firstPrompts.ContainsKey(sessionId));
}
