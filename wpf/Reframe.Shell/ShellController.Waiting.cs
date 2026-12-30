using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What waits for a thread and is not typed in (#1120): its sender hears of it, a client that stands at another screen for long is started
/// anew once, and what comes back says why (<see cref="MessageWaits"/> decides).</summary>
sealed partial class ShellController
{
    /// <summary>The threads seen at something else than their free prompt.</summary>
    readonly Dictionary<string, OffPrompt> elsewhere = [];
    readonly ScreenLog screensLogged = new();
    readonly HashSet<string> startingAnew = [];

    /// <summary>Starts the client of a thread anew for what waits for it: true when it runs again, false when that was not possible, null when it is not
    /// the time (its screen changed, it is in use). Tests give their own.</summary>
    internal Func<SessionRecord, Task<bool?>>? StartsAnew { get; set; }

    /// <summary>What a client shows instead of its prompt, in the log.</summary>
    void LogScreen(string sessionId, ClientScreen.Stand? screen)
    {
        if (screen is null || !screensLogged.IsNew(sessionId, screen)) return;
        TaskLog($"{sessionId}: its client shows:");
        foreach (var line in screen.Lines) TaskLog($"{sessionId}: | {line}");
    }

    /// <summary>A message could not go in, as the thread's client stands at something else than its free prompt.</summary>
    /// <param name="text">What was to be typed.</param>
    internal void StandsElsewhere(string sessionId, string text, NotNow no, DateTimeOffset now)
    {
        LogScreen(sessionId, no.Screen);
        if (!elsewhere.ContainsKey(sessionId))
        {
            TaskLog($"typing into {sessionId} waits: {no.Why}");
            // Started anew for it already: the user is told once that this did not help.
            if (text != Starting && !RunsWaitingFor(sessionId).Exists(r => r.Marks.HasFlag(WaitMarks.Restarted)))
                toasts?.Show(sessionId, $"A message waits: {State.Sessions.GetValueOrDefault(sessionId)?.Name ?? "thread"}", $"It is not typed in, as {no.Why}. Look in its terminal.");
        }
        elsewhere[sessionId] = OffPrompt.After(elsewhere.GetValueOrDefault(sessionId), no, now);
    }

    List<PendingRun> RunsWaitingFor(string sessionId) =>
        [.. pendingRuns.Values.Where(r => r is { Superseded: false, Typing: false, Unsure: null, Task.NewChat: false } && r.Task.TargetThreadId == sessionId).OrderBy(r => r.Order)];

    /// <summary>At each tick, for each thread that something waits for.</summary>
    internal void TickWaiting(DateTimeOffset now)
    {
        foreach (var id in pendingRuns.Values.Select(r => r.Task.TargetThreadId).Distinct().ToList())
        {
            if (!State.Sessions.TryGetValue(id, out var record) || RunsWaitingFor(id) is not { Count: > 0 } waiting) continue;
            if (elsewhere.TryGetValue(id, out var at) && Runs(id) && CanTypeInNow(record) && LimitedUntil(id) is null)
            {
                if (MessageWaits.LooksDue(waiting, at, now) is { Count: > 0 } stuck) NeedsLook(record, stuck, restarted: true);
                else if (MessageWaits.RestartDue(waiting, at, HoldsText(id, at.Screen), LastUserAt(id), now) && MayStartAnew(record, now)) _ = StartAnewAsync(record);
            }
            var reason = WhyWaits(record, waiting);
            foreach (var (sender, messages) in MessageWaits.NoticesDue(waiting, reason, now, Runs))
                _ = TellMarkedAsync(sender, messages, WaitMarks.Told, MessageWaits.Notice(messages, reason!, now));
        }
    }

    /// <summary>What holds the messages for a thread; null when nothing does, or it is only at work.</summary>
    WaitReason? WhyWaits(SessionRecord record, List<PendingRun> waiting)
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
        var anew = at.Screen is not null && !HoldsText(id, at.Screen) && !waiting.Exists(r => r.Marks.HasFlag(WaitMarks.Restarted));
        return new(at.Why.Replace("a text of yours", "a text of the user's"), "Reframe looks again every minute, and delivers once its prompt is free." + (anew
            ? $" If that takes {MessageWaits.RestartAfter.TotalMinutes:0} minutes and nobody uses the thread, its client is started anew once, with its conversation." : ""));
    }

    string SignInWhy(SessionRecord record) => (record.Launch.Provider ?? "chatgpt") == "gemini" ? "Gemini is not signed in"
        : proxy.State == Core.ProxyState.Up ? "ChatGPT is not signed in" : "the proxy does not answer";

    /// <summary>Whether the thread's prompt holds a text that would be lost with its client. What Reframe itself left there would not be missed.</summary>
    bool HoldsText(string sessionId, ClientScreen.Stand? screen) =>
        InputGuard.HasUnsent(sessionId) || screen is { HoldsText: true } && LeftBehind(sessionId) is null;

    DateTimeOffset? LastUserAt(string sessionId)
    {
        var key = InputGuard.LastUserKey(sessionId);
        return chatSentAt.TryGetValue(sessionId, out var chat) && !(key > chat) ? chat : key;
    }

    /// <summary>Idle, and nothing is on its way there but what waits. The user may have left it in view: what they did there is asked separately.</summary>
    bool MayStartAnew(SessionRecord record, DateTimeOffset now) =>
        !startingAnew.Contains(record.Id) && !clientMoving.Contains(record.Id) && InUse(record.Id, record, waitingAside: true) is null && record.PausedAt is null
        && !SignInBlocks(record) && LimitedUntil(record.Id) is null && UnsureIn(record.Id) is null && !(WakeupOf(record.Id)?.At - now < ClientMoveBeforeWake);

    async Task StartAnewAsync(SessionRecord record)
    {
        var id = record.Id;
        if (!startingAnew.Add(id)) return;
        try
        {
            var began = await (StartsAnew ?? RestartForWaitingAsync)(record);
            if (began is null || Quitting) return;
            var waiting = RunsWaitingFor(id);
            foreach (var run in waiting) run.Marks |= WaitMarks.Restarted;
            if (began == true) elsewhere.Remove(id);
            else NeedsLook(record, waiting, restarted: false);
        }
        catch (Exception e)
        {
            TaskLog($"{id}: its client was not started anew: {e.Message}");
        }
        finally
        {
            startingAnew.Remove(id);
        }
    }

    /// <summary>Looks once more at the thread, then ends its client and resumes its conversation, as a move to another client does.</summary>
    async Task<bool?> RestartForWaitingAsync(SessionRecord record)
    {
        var id = record.Id;
        if (!HostSessions.TryGetValue(id, out var hosted)) return null;
        // Without a conversation there is nothing to resume.
        var (used, wake) = await TranscriptNowAsync(record, hosted.Pid);
        if (await ScreenOfAsync(id) is not var (data, rows)) return null;
        var look = ClientScreen.Of(data, rows, IsGemini(id));
        // Nothing is waited for between these questions and the end of the client.
        if (Quitting || HostSessions.GetValueOrDefault(id)?.Instance != hosted.Instance || !elsewhere.TryGetValue(id, out var at)) return null;
        if (!look.Survey && look.At is not (Standing.Other or Standing.Unknown))
        {
            // Something else by now: the next tick tries to type.
            elsewhere[id] = at with { Seen = default };
            return null;
        }
        var (now, waiting) = (DateTimeOffset.Now, RunsWaitingFor(id));
        if (HoldsText(id, ClientScreen.StandOf(data, rows, IsGemini(id))) || now - LastUserAt(id) < MessageWaits.RestartAfter || waiting.Count == 0
            || InUse(id, record, waitingAside: true) is not null || record.PausedAt is not null || UnsureIn(id) is not null) return null;
        // Before the wait: a stop of Reframe meanwhile keeps that it was done.
        foreach (var run in waiting) run.Marks |= WaitMarks.Restarted;
        if (used is null || !State.Windows.Any(w => LayoutActions.WindowHasSession(w, id))) return false;
        if (wake is not null && WakeupOf(id) is null) wakeups[id] = wake;
        TaskLog($"{id}: {waiting.Count} message(s) wait, as its client shows something else than its prompt since {at.Since.LocalDateTime:HH:mm:ss}: it is started anew");
        elsewhere.Remove(id);
        return await RestartAsync(id, "tasks", "a new process of its client");
    }

    /// <summary>Starting its client anew did not help: whoever sent the messages is told, and the user once.</summary>
    void NeedsLook(SessionRecord record, List<PendingRun> messages, bool restarted)
    {
        var at = elsewhere.GetValueOrDefault(record.Id);
        if (at is not { UserTold: true })
        {
            TaskLog($"{record.Id}: needs a look: {MessageWaits.LookWhy(restarted)}");
            toasts?.Show(record.Id, $"Needs a look: {record.Name ?? "thread"}", $"A message waits, but {MessageWaits.LookWhy(restarted)}. Look in its terminal.");
            if (at is not null) elsewhere[record.Id] = at with { UserTold = true };
        }
        foreach (var group in messages.GroupBy(r => r.Sender is { } sender && State.Sessions.ContainsKey(sender) ? sender : ""))
        {
            // A sender that has ended is told when it runs again, if they still wait then.
            if (group.Key == "") foreach (var run in group) run.Marks |= WaitMarks.NeedsLook;
            else if (Runs(group.Key)) _ = TellMarkedAsync(group.Key, [.. group], WaitMarks.NeedsLook | WaitMarks.Told, MessageWaits.LookNotice([.. group], restarted));
        }
    }

    /// <summary>Tells a sender something of its messages, once.</summary>
    async Task TellMarkedAsync(string sender, List<PendingRun> messages, WaitMarks marks, string text)
    {
        var before = messages.ConvertAll(m => m.Marks);
        foreach (var run in messages) run.Marks |= marks;
        TaskLog($"wake: {sender} is told of {messages.Count} message(s) that wait for {messages[0].Task.TargetThreadId}");
        if (await TypeIntoAsync(sender, text) || stopKept) return;
        // Ended just now.
        for (var n = 0; n < messages.Count; n++) messages[n].Marks &= before[n] | ~marks;
    }

    /// <summary>Tells the sender of a message what became of it; one that has ended meanwhile, at its next start.</summary>
    async Task TellSenderAsync(string? senderId, string text)
    {
        if (senderId is not { Length: > 0 } || Runs(senderId) && (await TypeIntoAsync(senderId, text) || stopKept) || !State.Sessions.TryGetValue(senderId, out var sender)) return;
        var now = DateTimeOffset.Now.ToUnixTimeMilliseconds();
        Hold(new HeldMessage(senderId, StateValues.SessionLabel(sender.Name, sender.ClaudeName, sender.Cwd), "", "Reframe", text, now, KeptSince: now));
    }

    /// <summary>A running thread was ended on purpose: what waits for it goes back to whoever sent it.</summary>
    /// <param name="by">The thread that ended it, or "" for the user.</param>
    void EndedWhileWaiting(string sessionId, string by)
    {
        foreach (var run in pendingRuns.Values.Where(r => r is { Superseded: false, Unsure: null, Task.NewChat: false } && r.Task.TargetThreadId == sessionId).ToList())
        {
            run.EndedBy = by;
            // One being typed in just now follows at the next tick.
            if (!run.Busy) ComesBack(run);
        }
    }

    /// <summary>Whether the run goes no further, as its thread was ended on purpose.</summary>
    bool CameBack(PendingRun run)
    {
        if (run.EndedBy is null) return false;
        if (!Runs(run.Task.TargetThreadId)) return ComesBack(run);
        run.EndedBy = null;
        return false;
    }

    bool ComesBack(PendingRun run)
    {
        var by = run.EndedBy!;
        run.EndedBy = null;
        var who = by == "" ? "the user" : by == run.Sender ? "you" : State.Sessions.TryGetValue(by, out var closer) ? $"the thread \"{StateValues.SessionLabel(closer.Name, closer.ClaudeName, closer.Cwd)}\"" : "Reframe";
        // Without a sender it goes on as for any ended thread (a task's run resumes it, once).
        if (run.HoldIfEnded is null)
        {
            if (run.Sender is null && run.ResumedAt is null) return false;
            Finish(run, false, $"{who} ended the thread while it waited");
            return true;
        }
        if (run.Sender is null) return false;
        HoldAgain(run);
        if (by != run.Sender)
            _ = TellSenderAsync(run.Sender, $"[Reframe: {who} ended the thread \"{run.Task.Name}\" while your message waited. It is kept and given to the thread when it next starts; send it with wake: true to start it now. You need not answer this.]");
        return true;
    }

    /// <summary>A message sent without wake, whose thread has ended: held until that next runs.</summary>
    void HoldAgain(PendingRun run)
    {
        pendingRuns.Remove(run.Task.Id);
        // Its 14 days start again: it waited in the queue (perhaps paused) meanwhile.
        Hold((run.HoldIfEnded! with { KeptSince = DateTimeOffset.Now.ToUnixTimeMilliseconds(), Marks = run.Marks }).With(null));
    }
}
