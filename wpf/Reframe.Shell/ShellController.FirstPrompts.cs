using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A new Gemini thread's first prompt. agy starts its MCP servers (Reframe's thread tools among them) only when
/// its first turn starts, and that turn runs with the tools it had before: none of Reframe's (a subthread then cannot
/// report with message_thread). No slash command starts them. So the prompt is kept out of the spawn
/// (SpawnPlans.Input); Reframe first types in a short starting message (<see cref="Starting"/>), which brings the tools
/// up, and types the prompt in once that turn has ended: it runs as the thread's second turn, with the tools. A new
/// Gemini thread opened without a prompt (the user writes the first one in its tile) gets the starting message too, so
/// the user's first message already has the tools; not when the user has started writing or sent one first.</summary>
sealed partial class ShellController
{
    /// <summary>How long agy is given to draw its prompt before the starting message is typed in (typing re-presses
    /// Enter until the prompt is taken).</summary>
    static readonly TimeSpan StartingAfter = TimeSpan.FromSeconds(8);

    const string Starting = SentText.Starting;

    /// <summary>Session id → the first prompt it waits to be given.</summary>
    internal readonly Dictionary<string, FirstBrief> firstPrompts = [];

    /// <summary>Every fresh agy process (a new thread, a resume, a restart) brings Reframe's tools up only once a turn
    /// starts, so it gets the starting turn before Reframe's messages go in: a report asked for after a restart then
    /// has message_thread. Only a thread started as new (<paramref name="requested"/>, not a resume that found no
    /// conversation) gets its own prompt after it.</summary>
    void AwaitToolsForFirstPrompt(SessionRecord record, string requested)
    {
        if (record.Launch.Provider != "gemini") return;
        // A brief kept as a held message or queued (KeepPendingMessages, a pause) is no longer its InitialPrompt.
        var fresh = requested == "new" && record.Used != true;
        var waiting = firstPrompts[record.Id] = new FirstBrief(fresh && record.Launch.InitialPrompt is { Length: > 0 } prompt ? prompt : null);
        _ = StartAsync(record.Id, waiting);
    }

    /// <summary>Tries at the starting message: agy can drop what is typed in while it reloads (no input reaches it,
    /// whatever the Enters), so it is typed in again a little later.</summary>
    const int StartingTries = 3;

    async Task StartAsync(string sessionId, FirstBrief waiting)
    {
        await Task.Delay(StartingAfter);
        for (var attempt = 1; attempt <= StartingTries; attempt++)
        {
            if (!firstPrompts.TryGetValue(sessionId, out var now) || now != waiting) return;
            // Ended before it: nothing waits for it any more (a resumed thread is not "new" and gets no entry again).
            if (!Runs(sessionId))
            {
                firstPrompts.Remove(sessionId);
                return;
            }
            // Its client still starting (no status yet): the next try.
            if (waiting.Text is null && StatusOf(sessionId) == "starting")
            {
                if (attempt < StartingTries) await Task.Delay(StartingAfter);
                continue;
            }
            // Without a prompt of its own: the user writes in it, or sent a first message already (that turn brings the
            // tools up for the next one); a starting message now would only queue behind it.
            if (waiting.Text is null && (InputGuard.UserOwns(sessionId) || StatusOf(sessionId) != "idle"))
            {
                firstPrompts.Remove(sessionId);
                TaskLog($"first prompt: {sessionId} is in use already; no starting message");
                return;
            }
            // Its own prompt waits and it works already (the user sent a message): that turn brings the tools up (a
            // starting message would only be lost in it); the prompt goes in once it has ended. A draft only waits:
            // the starting message is typed in once the user sends or clears it.
            if (waiting.Text is not null && StatusOf(sessionId) == "busy")
            {
                waiting.Started = true;
                waiting.SeenBusy = true;
                TaskLog($"first prompt: {sessionId} is in use already; its prompt follows that turn");
                return;
            }
            waiting.Started = true;
            // At its prompt with background tasks: a turn ran already (the user's), so its tools are up; the prompt goes in.
            if (waiting.Text is not null && StatusOf(sessionId) == "background")
            {
                TaskLog($"first prompt: {sessionId} had a turn already; its prompt goes in");
                await GiveFirstPromptAsync(sessionId);
                return;
            }
            // Written only while this is still the thread's attempt and it is idle (the user may have sent a draft
            // meanwhile: that turn then brings the tools up, and the prompt follows it).
            if (await TypeInAsync(sessionId, Starting, ready: () => firstPrompts.GetValueOrDefault(sessionId) == waiting
                && StatusOf(sessionId) == "idle", wanted: () => firstPrompts.GetValueOrDefault(sessionId) == waiting) == Typed.Yes)
            {
                TaskLog($"first prompt: {sessionId} was given the starting message" + (attempt > 1 ? $" (try {attempt})" : ""));
                return;
            }
            // Taken after all (the thread turned busy late), or not known: a turn gives the prompt. One that never came has it typed in
            // again, only in an empty prompt; twice it does no harm.
            if (waiting.SeenBusy) return;
            if (attempt < StartingTries) await Task.Delay(StartingAfter);
            if (waiting.SeenBusy) return;
        }
        // A thread without a prompt of its own: nothing to give (the user's first message brings the tools up).
        if (waiting.Text is null)
        {
            if (firstPrompts.TryGetValue(sessionId, out var blank) && blank == waiting) firstPrompts.Remove(sessionId);
            TaskLog($"first prompt: {sessionId} could not be given the starting message; its first message runs without the tools");
            return;
        }
        // The prompt is not lost: it goes in now, as the first turn (without Reframe's thread tools, which agy brings
        // up only once a turn starts; the thread can still use them from its next turn).
        TaskLog($"first prompt: {sessionId} could not be given the starting message; its first prompt goes in without it");
        if (firstPrompts.TryGetValue(sessionId, out var still) && still == waiting) await GiveFirstPromptAsync(sessionId);
    }

    /// <summary>A Gemini thread waiting for its first prompt: other messages wait too, so none goes in before it.</summary>
    bool AwaitsFirstPrompt(string sessionId) => firstPrompts.ContainsKey(sessionId);

    /// <summary>The thread's status changed: once the starting turn has run (busy, then idle), the prompt goes in.</summary>
    internal void FirstPromptStatusChanged(string sessionId)
    {
        if (!firstPrompts.TryGetValue(sessionId, out var waiting) || !waiting.Started) return;
        var status = Runs(sessionId) ? StatusOf(sessionId) : "ended";
        if (status == "busy") waiting.SeenBusy = true;
        else if (status == "ended") FirstPromptThreadEnded(sessionId);
        // Idle, or at its prompt with background tasks going on: either takes the prompt.
        else if (waiting.SeenBusy && status is "idle" or "background") _ = GiveFirstPromptAsync(sessionId);
    }

    /// <summary>The thread of a waiting first prompt has ended. One whose starting turn is over is kept as a message for its next start; when that cannot
    /// be saved it stays here, and with its thread. One that is being typed in belongs to that send.</summary>
    void FirstPromptThreadEnded(string sessionId)
    {
        if (!firstPrompts.TryGetValue(sessionId, out var waiting) || waiting.Giving) return;
        if (waiting is not { Due: true, Text: { } text } || !State.Sessions.TryGetValue(sessionId, out var record)) firstPrompts.Remove(sessionId);
        else TaskLog($"first prompt: {sessionId} has ended before it was given its first prompt; {(KeepFirstPrompt(record, text) ? "kept for its next start" : "it could not be saved")}");
    }

    /// <summary>The thread's tools server says agy listed its tools (during the starting turn).</summary>
    Task ToolsReadyAsync(string? sessionId)
    {
        if (sessionId is not null && firstPrompts.ContainsKey(sessionId)) TaskLog($"first prompt: {sessionId} has its tools");
        return Task.CompletedTask;
    }

    /// <summary>At each tick: those that waited for the kept messages, before anything else is given.</summary>
    void GiveFirstPrompts()
    {
        foreach (var id in firstPrompts.Keys.ToList()) FirstPromptStatusChanged(id);
    }

    async Task GiveFirstPromptAsync(string sessionId)
    {
        if (!firstPrompts.TryGetValue(sessionId, out var waiting) || waiting.Giving || !State.Sessions.TryGetValue(sessionId, out var record)) return;
        if (waiting.Text is not { } text)
        {
            firstPrompts.Remove(sessionId);
            TaskLog($"first prompt: {sessionId} has had its starting turn; the user writes its first message");
            return;
        }
        // Its starting turn is over. It stays here, and everything else for the thread behind it, until something may be given again.
        waiting.SeenBusy = waiting.Due = true;
        if (KeptPending) return;
        // Paused (from the top bar) after its starting turn: the first prompt waits in the thread's queue for Continue
        // (kept over a restart, as the queue is).
        if (record.PausedAt is not null)
        {
            QueueFirstPrompt(record, text, "the thread is paused");
            return;
        }
        // Still awaited until it is in: nothing else goes in with or before it.
        waiting.Giving = true;
        var typed = Typed.No;
        try
        {
            // A long one through a file, as a long message to a thread.
            var prompt = ThroughFile(record, text, out var given);
            // Not written: it waits here again, from the same moment on.
            typed = await TypeInAsync(sessionId, prompt, send: Direct(sessionId, prompt, stays: () => firstPrompts[sessionId] = new FirstBrief(text) { Started = true, SeenBusy = true, Due = true }));
            if (typed is Typed.Yes or Typed.Unsure) MessageFileDelivered(sessionId, given);
            else if (typed == Typed.Held && !stopKept) DiscardUnsent([given]);
        }
        finally
        {
            waiting.Ended(typed is Typed.Yes or Typed.Unsure);
            if (firstPrompts.TryGetValue(sessionId, out var still) && still == waiting) firstPrompts.Remove(sessionId);
        }
        TaskLog(typed switch
        {
            Typed.Yes => $"first prompt: {sessionId} was given its first prompt",
            Typed.Unsure => $"first prompt: {sessionId} was given its first prompt; it is not known yet whether it arrived",
            Typed.Held => $"first prompt: {sessionId} could not take it yet; its first prompt waits",
            _ => $"first prompt: {sessionId} could not be given its first prompt",
        });
        if (typed == Typed.Unsure) GaveFirstPrompt(record);
        // For the thread's own reasons (the user writes in it): in its queue, unless a stop has kept it.
        if (typed == Typed.Held && !Quitting && !KeptPending && firstPrompts.TryGetValue(sessionId, out var again) && !again.Giving) QueueFirstPrompt(record, text, "it could not take it yet");
    }

    /// <summary>Its first prompt as a kept message, before everything that was sent to the thread since it was opened.</summary>
    static HeldMessage FirstPromptOf(SessionRecord record, string text) =>
        new(record.Id, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), "", "Reframe", text, (long)record.CreatedAt, KeptSince: DateTimeOffset.Now.ToUnixTimeMilliseconds());

    /// <summary>Keeps its first prompt as a message; false when that could not be saved: it stays the thread's.</summary>
    bool KeepFirstPrompt(SessionRecord record, string text)
    {
        var message = FirstPromptOf(record, text);
        Held.Add(message);
        if (!SaveHeld())
        {
            Held.Remove(message);
            return false;
        }
        firstPrompts.Remove(record.Id);
        GaveFirstPrompt(record);
        return true;
    }

    /// <summary>Puts its first prompt in its thread's queue, once it is saved.</summary>
    void QueueFirstPrompt(SessionRecord record, string text, string why)
    {
        if (!KeepFirstPrompt(record, text)) return;
        TaskLog($"first prompt: {record.Id}: {why}; it waits in the thread's queue");
        DeliverHeld(DateTimeOffset.Now);
    }

    /// <summary>Its first prompt was given, or is saved as a message: a later start without a conversation (it never took
    /// one) does not give it again.</summary>
    void GaveFirstPrompt(SessionRecord record)
    {
        record.Launch.InitialPrompt = null;
        SaveSoon();
    }
}
