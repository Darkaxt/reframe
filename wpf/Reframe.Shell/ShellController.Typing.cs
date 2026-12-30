using System.Diagnostics;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Typing Reframe's messages into threads.</summary>
sealed partial class ShellController
{
    /// <summary>A text that got its Enter, until the client tells that it took it.</summary>
    /// <param name="AnyTurn">A Gemini thread that did nothing before: its client does not tell the text of a turn, and this one is its next.</param>
    /// <param name="Typer">Its record: what the client tells before its first Enter is of something else.</param>
    sealed record SubmitWait(SentText Text, TaskCompletionSource Taken, bool AnyTurn, PromptTyper Typer)
    {
        public bool Entered => Typer.Sent is { Entered: true };
    }

    /// <summary>Session id → what was typed in and waits to be taken.</summary>
    readonly Dictionary<string, SubmitWait> submitWaits = [];

    /// <summary>The client tells that a prompt was submitted (<paramref name="prompt"/>, null when it does not tell which), or that a turn
    /// ended: what waits for that has arrived.</summary>
    void ClientTook(string sessionId, string? prompt)
    {
        if (submitWaits.TryGetValue(sessionId, out var wait) && wait.Entered && (prompt is null ? wait.AnyTurn : wait.Text.IsIn(prompt)))
        {
            submitWaits.Remove(sessionId);
            wait.Taken.TrySetResult();
        }
        if (UnsureIn(sessionId) is { } unsure && unsure.Text.IsIn(prompt)) Arrived(sessionId, unsure, "delivered, as its client told later");
        if (leftBehind.GetValueOrDefault(sessionId)?.Text.IsIn(prompt) == true) leftBehind.Remove(sessionId);
    }

    /// <summary>Looks in the conversation for what just got its Enter, until it is known or no longer waited for: a client at work queues a message, and
    /// tells of it only when its turn comes.</summary>
    async Task LookForAsync(string sessionId, SubmitWait wait)
    {
        for (var pause = 500; ; pause = Math.Min(pause * 2, 4000))
        {
            await System.Threading.Tasks.Task.Delay(pause);
            if (submitWaits.GetValueOrDefault(sessionId) != wait || wait.Typer.Sent is not { Entered: true } sent) return;
            if (!await ArrivedAsync(sessionId, sent)) continue;
            if (submitWaits.GetValueOrDefault(sessionId) == wait) submitWaits.Remove(sessionId);
            wait.Taken.TrySetResult();
            return;
        }
    }

    /// <summary>Whether the thread's conversation shows that it arrived.</summary>
    async Task<bool> ArrivedAsync(string sessionId, UnsureDelivery sent) =>
        State.Sessions.TryGetValue(sessionId, out var record) && sent.ArrivedIn(await SaidInAsync(record, sent.Since));

    /// <summary>Types the text into the thread (a bracketed paste, then Enter a moment later), through a view of its own.
    /// It waits in the thread's queue while the user writes in it.</summary>
    async Task<bool> TypeIntoAsync(string sessionId, string text) => await TypeInAsync(sessionId, text) != Typed.No;

    /// <summary>What became of a message for a thread: typed in, not typed, or not written and waiting (in the thread's
    /// queue as a notice; with <c>requeue</c> false, the caller keeps it). Unsure: it got its Enter and it is not known whether it
    /// arrived; it is looked for (<see cref="SettleAsync"/>; with <c>requeue</c> false, by the caller).</summary>
    enum Typed { No, Yes, Held, Unsure }

    readonly DirectSends directSends = new();

    /// <summary>The one owner of a text for a thread from here on, whatever is waited for before it is written: whoever takes it ends it, or passes it
    /// on to <see cref="TypeInAsync"/> (#1018). Null for a thread that is not there.</summary>
    /// <param name="kept">Told when the text becomes a message of the thread's queue, or of the next start.</param>
    DirectSend? Direct(string sessionId, string text, bool theirs = false, Action? kept = null)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record)) return null;
        var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        return directSends.Begin(new HeldMessage(sessionId, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), "", "Reframe", text, now, KeptSince: now, Theirs: theirs), kept);
    }

    /// <summary>Its end, once: it goes in its thread's queue when it has to wait or to be looked for.</summary>
    void EndDirect(DirectSend? send, Typed typed)
    {
        if (send is not null && directSends.End(send, typed == Typed.Held, typed == Typed.Unsure) is { } waits)
            TaskLog($"{WakeRun(waits, resume: false).Task.Id}: a notice of {waits.Text.Length} characters for {waits.TargetId} waits in its queue");
    }

    /// <summary>Types a text in after something else that it has to follow; a stop of Reframe meanwhile keeps it.</summary>
    async Task TypeAfterAsync(string sessionId, string text, Func<Task> before)
    {
        var send = Direct(sessionId, text);
        try
        {
            await before();
        }
        catch
        {
            EndDirect(send, Typed.Held);
            throw;
        }
        await TypeInAsync(sessionId, text, send: send);
    }

    /// <summary><see cref="TypeIntoAsync"/>, telling a message held back by a pause from one typed in. A text that needs a proof and that the caller does
    /// not keep has a record of its own from here on (<see cref="DirectSends"/>): when it has to wait or to be looked for it goes in the thread's queue,
    /// once and only here, and a stop of Reframe keeps it (#1018). Every text for a paused thread waits (<see cref="SendCheck.HeldByPause"/>), also one
    /// whose broadcast has <paramref name="taken"/> the prompt; <paramref name="theirs"/>: it is the user's own text, also where it waits then.</summary>
    /// <param name="continues">It is Continue, which ends the pause.</param>
    /// <param name="pauses">It is the pause request itself.</param>
    /// <param name="kept">Told when the text becomes a message of the thread's queue, or of the next start.</param>
    /// <param name="ready">Whether it may be written now, asked right before the paste.</param>
    /// <param name="wanted">Whether it is still to be sent, asked right before the paste and each Enter (<see cref="SendCheck"/>): the run, its task or
    /// whatever it is for can be gone by then.</param>
    /// <param name="writing">Told right before it is written, with its record.</param>
    /// <param name="send">Its owner, for a text that has one already (<see cref="Direct"/>).</param>
    async Task<Typed> TypeInAsync(string sessionId, string text, bool interrupt = false, IDisposable? taken = null, bool requeue = true,
        bool continues = false, bool pauses = false, Func<bool>? ready = null, Action<UnsureDelivery>? writing = null, bool theirs = false, Func<bool>? wanted = null, Action? kept = null, DirectSend? send = null)
    {
        if (!requeue || !new SentText(text).NeedsProof || (send ??= Direct(sessionId, text, theirs, kept)) is null)
        {
            EndDirect(send, Typed.No);
            return await WriteInAsync(sessionId, text, interrupt, taken, requeue, continues || pauses, ready, writing, theirs, wanted);
        }
        var typed = Typed.No;
        try
        {
            typed = await WriteInAsync(sessionId, text, interrupt, taken, requeue, continues || pauses, ready, sent =>
            {
                send.Record = sent;
                writing?.Invoke(sent);
            }, theirs, wanted);
        }
        finally
        {
            EndDirect(send, typed);
        }
        return typed;
    }

    /// <summary>The writing itself, for <see cref="TypeInAsync"/>, which queues what waits.</summary>
    /// <param name="exempt">A pause does not hold it.</param>
    async Task<Typed> WriteInAsync(string sessionId, string text, bool interrupt, IDisposable? taken, bool requeue, bool exempt, Func<bool>? ready, Action<UnsureDelivery>? writing, bool theirs, Func<bool>? wanted)
    {
        var queued = taken is null;
        var sent = new SentText(text);
        // Not written, for certain: a queued batch (requeue false) stays in the queue, and what has only this send goes there.
        Typed NotWritten() => !requeue || DirectSends.WaitsUnwritten(sent, Writable, State.Sessions.ContainsKey(sessionId), Runs(sessionId)) ? Typed.Held : Typed.No;
        // The host that runs the thread: an older host keeps the threads it ran before Reframe was updated.
        if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return NotWritten();
        if (HeldBack(sessionId, text, exempt) is { } early) return early;
        // Before the kept messages are read only the user's own words go in; anything else waits in the queue.
        if (requeue && !theirs && sent.NeedsProof && KeptPending && Runs(sessionId) && State.Sessions.ContainsKey(sessionId)) return Typed.Held;
        // Reframe's own note when the prompt is not free (the user writes in the thread, or another message is being
        // typed in, or may still stand there): it waits in the thread's queue (kept over a restart) instead of in memory here.
        if (queued && requeue && sent.NeedsProof && (!InputGuard.Free(sessionId) || UnsureIn(sessionId) is not null)
            && State.Sessions.ContainsKey(sessionId))
        {
            TaskLog($"typing into {sessionId} waits: {(InputGuard.UserOwns(sessionId) ? "the user is writing in it" : "another message is being typed in")}");
            return Typed.Held;
        }
        if (queued && InputGuard.UserOwns(sessionId)) TaskLog($"typing into {sessionId} waits: the user is writing in it");
        // The user's own typing into this thread waits until the message is in.
        using var hold = queued ? await InputGuard.TakeAsync(sessionId) : null;
        if (!connection.IsOpen || !Runs(sessionId)) return NotWritten();
        var view = connection.CreateView(sessionId);
        var (pasted, beforeEnter) = (false, false);
        var typer = TyperOf(sessionId, view, () => wanted?.Invoke() == false ? "it is not wanted any more" : PauseHolds(sessionId, text, exempt) ? "its thread is paused" : null);
        try
        {
            await view.OpenAsync();
            if (await NotNowAsync(sessionId, sent, requeue, theirs, typer) is { } later) return later;
            // The last check, with nothing awaited between it and the writing.
            if (LastCheck(sessionId, text, requeue, theirs, exempt, ready) is { } late) return late;
            if (interrupt)
            {
                await view.InputAsync(Broadcast.Background);
                await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
                // It can have brought something else up.
                if (await NotNowAsync(sessionId, sent, requeue, theirs, typer) is { } changed) return changed;
                if (LastCheck(sessionId, text, requeue, theirs, exempt, ready) is { } since) return since;
            }
            var refused = await typer.PasteAsync(sent, record =>
            {
                writing?.Invoke(record);
                writesBeforeEnter++;
                (pasted, beforeEnter) = (true, true);
            });
            if (refused is not null) return NotTyped(sessionId, sent, requeue, theirs, refused);
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
            if (!await typer.SeenAsync(sent)) return await NotSeenAsync(sessionId, sent, requeue, theirs, typer, broke: !view.Connected);
            return await EnterAsync(sessionId, sent, requeue, typer, theirs, () =>
            {
                beforeEnter = false;
                WriteEntered();
            });
        }
        catch (Exception e)
        {
            Trace.WriteLine($"typing into {sessionId} failed: {e.Message}");
            TaskLog($"typing into {sessionId} failed: {e.Message}");
            // Not what an earlier send left there.
            if (pasted && typer.Sent is { Entered: true } maybe) return NotKnown(sessionId, maybe, requeue);
            // Pasted, maybe: it goes before the next text.
            if (beforeEnter && typer.Sent is { } left) leftBehind[sessionId] = left;
            return requeue || pasted ? NotWritten() : Typed.No;
        }
        finally
        {
            if (beforeEnter) WriteEntered();
            view.Close();
            if (queued && PromptHistory.IsReframes(text)) PruneHistorySoon();
        }
    }

    /// <summary>What the user sent was taken, unless its turn has told so already (one that was refused since still has to go on).</summary>
    void TheirsTaken(string sessionId)
    {
        if (userTurns.Pending(sessionId) && userTurns.Sent(sessionId, DateTimeOffset.Now)) UserSent(sessionId);
    }

    /// <summary>Enter for the text that stands in the prompt, and what became of it. A long paste into a big session can still be read in when Enter
    /// comes, and that Enter is lost: it is pressed again while the text is seen there.</summary>
    async Task<Typed> EnterAsync(string sessionId, SentText sent, bool requeue, PromptTyper typer, bool theirs, Action entered)
    {
        // A thread at its prompt turns busy with it (UserPromptSubmit). A slash command (/rename, /model) runs in Claude Code itself and
        // never turns the thread busy.
        var status = StatusOf(sessionId);
        var turns = AtPrompt(status) && !sent.IsCommand;
        // A command says nothing of the task.
        theirs &= !sent.IsCommand;
        var wait = new SubmitWait(sent, new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously), turns && status == "idle" && IsGemini(sessionId), typer);
        submitWaits[sessionId] = wait;
        try
        {
            var became = await typer.EnterAsync(sent, wait.Taken.Task, () =>
            {
                entered();
                if (sent.NeedsProof) _ = LookForAsync(sessionId, wait);
                if (theirs) userTurns.Entered(sessionId, DateTimeOffset.Now);
                else userTurns.NotTheirs(sessionId);
                // A slash command (/goal) may only now start a turn.
                idleClock.Used(sessionId, DateTimeOffset.Now);
            });
            switch (became)
            {
                case Delivery.Taken:
                    if (theirs) TheirsTaken(sessionId);
                    // The starting message, without a proof: its turn follows, and whoever asks for its status next is told of it.
                    if (turns && !sent.NeedsProof && await System.Threading.Tasks.Task.WhenAny(wait.Taken.Task, System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(5))) != wait.Taken.Task)
                        TaskLog($"typing into {sessionId}: sent, but it was not seen working ({sent.Text.Length} characters; still {StatusOf(sessionId)})");
                    return Typed.Yes;
                case Delivery.Unsure:
                    return NotKnown(sessionId, typer.Sent!, requeue);
                default:
                    return await NotSeenAsync(sessionId, sent, requeue, theirs, typer);
            }
        }
        finally
        {
            if (submitWaits.GetValueOrDefault(sessionId) == wait) submitWaits.Remove(sessionId);
        }
    }
}
