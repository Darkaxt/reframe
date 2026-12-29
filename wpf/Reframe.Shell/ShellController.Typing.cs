using System.Diagnostics;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Typing Reframe's messages into threads.</summary>
sealed partial class ShellController
{
    /// <summary>A text that got its Enter, until the client tells that it took it.</summary>
    /// <param name="AnyTurn">Its thread did nothing before: any turn is this one's. Gemini's client does not tell the text of a turn.</param>
    sealed record SubmitWait(SentText Text, TaskCompletionSource Taken, bool AnyTurn);

    /// <summary>Session id → what was typed in and waits to be taken.</summary>
    readonly Dictionary<string, SubmitWait> submitWaits = [];

    /// <summary>The client tells that a prompt was submitted (<paramref name="prompt"/>, null when it does not tell which), or that a turn
    /// ended: what waits for that has arrived.</summary>
    void ClientTook(string sessionId, string? prompt)
    {
        if (submitWaits.TryGetValue(sessionId, out var wait) && (prompt is null ? wait.AnyTurn : wait.Text.IsIn(prompt)))
        {
            submitWaits.Remove(sessionId);
            wait.Taken.TrySetResult();
        }
        if (UnsureIn(sessionId) is { } unsure && unsure.Text.IsIn(prompt)) Arrived(sessionId, unsure, "delivered, as its client told later");
        if (leftBehind.GetValueOrDefault(sessionId)?.Text.IsIn(prompt) == true) leftBehind.Remove(sessionId);
    }

    /// <summary>Types the text into the thread (a bracketed paste, then Enter a moment later), through a view of its own.
    /// It waits in the thread's queue while the user writes in it.</summary>
    async Task<bool> TypeIntoAsync(string sessionId, string text) => await TypeInAsync(sessionId, text) != Typed.No;

    /// <summary>What became of a message for a thread: typed in, not typed, or not written and waiting (in the thread's
    /// queue as a notice; with <c>requeue</c> false, the caller keeps it). Unsure: it got its Enter and it is not known whether it
    /// arrived; it is looked for (<see cref="SettleAsync"/>; with <c>requeue</c> false, by the caller).</summary>
    enum Typed { No, Yes, Held, Unsure }

    /// <summary><see cref="TypeIntoAsync"/>, telling a message held back by a pause from one typed in. Reframe's own
    /// messages for a paused thread wait in its queue, checked again once it is their turn to type (the
    /// thread may have been paused while they waited); /goal waits for Continue (not given), other slash commands such as
    /// /model or /rename go in; a Gemini thread's starting message too. A broadcast has <paramref name="taken"/> the prompt; <paramref name="theirs"/>: it is the user's
    /// own text, also where it waits then.</summary>
    async Task<Typed> TypeInAsync(string sessionId, string text, bool interrupt = false, IDisposable? taken = null, bool requeue = true,
        bool continues = false, Func<bool>? ready = null, Action? writing = null, bool theirs = false)
    {
        var queued = taken is null;
        // Not written, for certain: a queued batch (requeue false) stays in the queue.
        var notWritten = requeue ? Typed.No : Typed.Held;
        // The host that runs the thread: an older host keeps the threads it ran before Reframe was updated.
        if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return notWritten;
        if (queued && !continues && HeldBack(sessionId, text, requeue, theirs) is { } early) return early;
        // Reframe's own note when the prompt is not free (the user writes in the thread, or another message is being
        // typed in, or may still stand there): it waits in the thread's queue (kept over a restart) instead of in memory here.
        if (queued && requeue && !text.StartsWith('/') && text != Starting && (!InputGuard.Free(sessionId) || UnsureIn(sessionId) is not null)
            && State.Sessions.TryGetValue(sessionId, out var busyTarget))
        {
            QueueNotice(busyTarget, text, InputGuard.UserOwns(sessionId) ? "the user is writing in its thread" : "another message is being typed in", theirs: theirs);
            return Typed.Held;
        }
        if (queued && InputGuard.UserOwns(sessionId)) TaskLog($"typing into {sessionId} waits: the user is writing in it");
        // The user's own typing into this thread waits until the message is in.
        using var hold = queued ? await InputGuard.TakeAsync(sessionId) : null;
        if (!connection.IsOpen || !Runs(sessionId)) return notWritten;
        var view = connection.CreateView(sessionId);
        var (beforeEnter, entered) = (false, false);
        var sent = new SentText(text);
        try
        {
            await view.OpenAsync();
            var typer = TyperOf(sessionId, view);
            if (await NotNowAsync(sessionId, sent, requeue && queued, theirs, typer) is { } later) return later;
            // The last check, with nothing awaited between it and the writing.
            if (queued && LastCheck(sessionId, text, requeue, theirs, continues, ready) is { } late) return late;
            if (!queued && ready?.Invoke() == false) return Typed.Held;
            if (interrupt)
            {
                await view.InputAsync(Broadcast.Background);
                await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
                // It can have brought something else up.
                if (await NotNowAsync(sessionId, sent, requeue && queued, theirs, typer) is { } changed) return changed;
                if (ready?.Invoke() == false) return Typed.Held;
            }
            writing?.Invoke();
            writesBeforeEnter++;
            beforeEnter = true;
            await typer.PasteAsync(sent);
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
            if (!await typer.SeenAsync(sent)) return await NotSeenAsync(sessionId, sent, requeue && queued, theirs, typer);
            return await EnterAsync(sessionId, sent, requeue, queued, typer, theirs, () =>
            {
                (beforeEnter, entered) = (false, true);
                WriteEntered();
            });
        }
        catch (Exception e)
        {
            Trace.WriteLine($"typing into {sessionId} failed: {e.Message}");
            TaskLog($"typing into {sessionId} failed: {e.Message}");
            // Pasted, maybe: it goes before the next text.
            if (beforeEnter) leftBehind[sessionId] = new UnsureDelivery(sent, DateTimeOffset.Now, ProcessOf(sessionId), Entered: false);
            return entered ? NotKnown(sessionId, sent, requeue, theirs) : Typed.No;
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
    async Task<Typed> EnterAsync(string sessionId, SentText sent, bool requeue, bool queued, PromptTyper typer, bool theirs, Action entered)
    {
        // A thread at its prompt turns busy with it (UserPromptSubmit). A slash command (/rename, /model) runs in Claude Code itself and
        // never turns the thread busy.
        var status = StatusOf(sessionId);
        var turns = AtPrompt(status) && !sent.Text.StartsWith('/');
        // A command says nothing of the task.
        theirs &= !sent.Text.StartsWith('/');
        var wait = new SubmitWait(sent, new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously), turns && status == "idle");
        submitWaits[sessionId] = wait;
        try
        {
            var became = await typer.EnterAsync(sent, wait.Taken.Task, () =>
            {
                entered();
                NoteEntered(sessionId);
                if (theirs) userTurns.Entered(sessionId, DateTimeOffset.Now);
                else userTurns.NotTheirs(sessionId);
                // A slash command (/goal) may only now start a turn.
                idleClock.Used(sessionId, DateTimeOffset.Now);
            }, () => !Runs(sessionId));
            switch (became)
            {
                case Delivery.Taken:
                    if (theirs) TheirsTaken(sessionId);
                    // Its status follows: whoever asks for it next is told of the turn.
                    if (turns && await System.Threading.Tasks.Task.WhenAny(wait.Taken.Task, System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(5))) != wait.Taken.Task)
                        TaskLog($"typing into {sessionId}: sent, but it was not seen working ({sent.Text.Length} characters; still {StatusOf(sessionId)})");
                    return Typed.Yes;
                case Delivery.Unsure:
                    return NotKnown(sessionId, sent, requeue, theirs);
                default:
                    return await NotSeenAsync(sessionId, sent, requeue && queued, theirs, typer, entered: became == Delivery.Still);
            }
        }
        finally
        {
            if (submitWaits.GetValueOrDefault(sessionId) == wait) submitWaits.Remove(sessionId);
        }
    }
}
