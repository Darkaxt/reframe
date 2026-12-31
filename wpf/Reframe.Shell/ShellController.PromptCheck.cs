using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Reframe's messages go in a thread's prompt and nowhere else (<see cref="PromptTyper"/>): what is not typed because the client
/// stands at something else, or because its provider's limit is reached, waits in the thread's queue.</summary>
sealed partial class ShellController
{
    /// <summary>The threads seen at something else than their free prompt: when last, why nothing went in, and whether the user was shown a notification.</summary>
    readonly Dictionary<string, (DateTimeOffset Seen, string Why, bool Notified)> elsewhere = [];
    static readonly TimeSpan LookAgainAfter = TimeSpan.FromMinutes(1);

    /// <param name="unwanted">Why what it is for is not to be sent any more, or null (<see cref="SendCheck"/>).</param>
    PromptTyper TyperOf(string sessionId, HostView view, Func<string?>? unwanted = null) => new(view.InputAsync, () => ScreenOfAsync(sessionId), () => OutputOf(view), IsGemini(sessionId),
        resets => NoteLimit(sessionId, resets),
        new SendCheck(() => LimitedUntil(sessionId), () => SignedOutOf(sessionId),
            () => !State.Sessions.ContainsKey(sessionId) ? "its thread is not in Reframe any more" : !Runs(sessionId) ? "its client has ended" : stopKept ? "Reframe stops" : unwanted?.Invoke()),
        () => ProcessOf(sessionId), (was, now) => Noted(sessionId, was, now));

    /// <summary>Which provider's sign-in the thread waits for, in words; null when a message can go in (<see cref="SignedOut"/> decides).</summary>
    string? SignedOutOf(string sessionId) =>
        SignedOut(sessionId, "", requeue: false, theirs: false) is null ? null : IsGemini(sessionId) ? "Gemini is not signed in" : "ChatGPT is not signed in";

    /// <summary>Whether a message may be typed into the thread now: null, or what becomes of it (<see cref="PromptTyper.ReadyAsync"/>). What an
    /// earlier send left in the prompt goes only by its own record (#927).</summary>
    async Task<Typed?> NotNowAsync(string sessionId, SentText sent, bool requeue, bool theirs, PromptTyper typer)
    {
        if (Limited(sessionId, sent.Text, requeue, theirs) is { } limited) return limited;
        if (await typer.ReadyAsync(sent, left: LeftBehind(sessionId)) is { } no)
            return NotTyped(sessionId, sent, requeue, theirs, no);
        elsewhere.Remove(sessionId);
        SeenEmpty(sessionId);
        // The sign-in can be lost meanwhile.
        return Limited(sessionId, sent.Text, requeue, theirs);
    }

    /// <summary>What becomes of a text that got no key, or was taken out again.</summary>
    Typed NotTyped(string sessionId, SentText sent, bool requeue, bool theirs, NotNow no)
    {
        if (!Runs(sessionId)) return requeue ? Typed.No : Typed.Held;
        // Nothing is wrong with its client.
        return Limited(sessionId, sent.Text, requeue, theirs)
            ?? (no.Unwanted ? Kept(sessionId, sent.Text, requeue, theirs, no.Why) : NotAtPrompt(sessionId, sent.Text, requeue, theirs, no));
    }

    /// <summary>Keeps in mind that the menu of a reached limit was seen on the thread's screen, until its provider takes requests again.</summary>
    void NoteLimit(string sessionId, DateTimeOffset? resets)
    {
        turnErrors.Observed(sessionId, resets, QuotaOf(sessionId), DateTimeOffset.Now);
        if (turnErrors.LimitedUntil(sessionId, DateTimeOffset.Now) is { } until) TaskLog($"{sessionId}: its client shows that its provider's limit is reached, until {until.LocalDateTime:ddd HH:mm}");
    }

    /// <summary>What is known of the quota of the thread's provider.</summary>
    ProviderQuota? QuotaOf(string sessionId)
    {
        var source = State.Sessions.GetValueOrDefault(sessionId)?.Launch.Provider switch { "anthropic" => "claude", "gemini" => "gemini", _ => "codex" };
        return Quotas.Shown.FirstOrDefault(q => q.Source == source);
    }

    /// <summary>Until when the thread's provider takes nothing; null when it does, as far as is known.</summary>
    DateTimeOffset? LimitedUntil(string sessionId)
    {
        turnErrors.Renewed(sessionId, QuotaOf(sessionId));
        return turnErrors.LimitedUntil(sessionId, DateTimeOffset.Now);
    }

    /// <summary>Until the limit of its provider resets, a thread takes only commands.</summary>
    Typed? Limited(string sessionId, string text, bool requeue, bool theirs)
    {
        if (SignedOut(sessionId, text, requeue, theirs) is { } signedOut) return signedOut;
        if (text.StartsWith('/') || LimitedUntil(sessionId) is not { } until) return null;
        return Kept(sessionId, text, requeue, theirs, $"its provider's limit is reached until {until.LocalDateTime:HH:mm}");
    }

    Typed NotAtPrompt(string sessionId, string text, bool requeue, bool theirs, NotNow no)
    {
        if (!Runs(sessionId)) return requeue ? Typed.No : Typed.Held;
        StandsElsewhere(sessionId, text, no);
        return Kept(sessionId, text, requeue, theirs, no.Why);
    }

    internal void StandsElsewhere(string sessionId, string text, NotNow no)
    {
        LogScreen(sessionId, no.Screen);
        var known = elsewhere.TryGetValue(sessionId, out var at);
        if (!known)
        {
            TaskLog($"typing into {sessionId} waits: {no.Why}");
            if (text != Starting) toasts?.Show(sessionId, $"A message waits: {State.Sessions.GetValueOrDefault(sessionId)?.Name ?? "thread"}", $"It is not typed in, as {no.Why}. Look in its terminal.");
        }
        elsewhere[sessionId] = (DateTimeOffset.Now, no.Why, known ? at.Notified : text != Starting);
    }

    /// <summary>Not typed in now: it waits (<see cref="TypeInAsync"/> queues it, or the caller has it), but for what is no use later.</summary>
    Typed Kept(string sessionId, string text, bool requeue, bool theirs, string why)
    {
        if (!requeue) return Typed.Held;
        if (!new SentText(text).NeedsProof || !State.Sessions.ContainsKey(sessionId)) return Typed.No;
        TaskLog($"typing into {sessionId} waits: {why}");
        return Typed.Held;
    }

    /// <summary>The text was typed and is not seen in the prompt: no Enter. Or it still stands there after its Enters. It is taken out again and waits; what cannot be taken out
    /// counts as a text of the user's, so that nothing else is typed behind it. After an Enter only what was seen there and cleared was not sent:
    /// gone before that, or not to be cleared, it is looked for (#929).</summary>
    /// <param name="broke">The connection broke, which a write does not tell: what was pasted is known, and goes before the next text by its record.</param>
    async Task<Typed> NotSeenAsync(string sessionId, SentText sent, bool requeue, bool theirs, PromptTyper typer, bool broke = false)
    {
        var text = sent.Text;
        var entered = typer.Sent is { Entered: true };
        // While Reframe stops it was kept as it stands there: the next start takes it out.
        var clean = !Quitting && await typer.TakeOutAsync();
        if (clean) SeenEmpty(sessionId);
        // Without its wait it was proven meanwhile; a command that is gone was taken.
        if (entered && (!submitWaits.ContainsKey(sessionId) || (sent.NeedsProof ? await ArrivedAsync(sessionId, typer.Sent!) : clean && !typer.TookOut)))
        {
            if (theirs) TheirsTaken(sessionId);
            return Typed.Yes;
        }
        submitWaits.Remove(sessionId);
        if (!clean && Quitting || entered && sent.NeedsProof && !(clean && typer.TookOut)) return NotKnown(sessionId, typer.Sent!, requeue);
        if (entered) userTurns.NotTheirs(sessionId);
        TaskLog($"typing into {sessionId}: the text ({text.Length} characters) {(typer.Refused is { } why ? $"may not go now ({why.Why})" : entered ? "stayed in the prompt after 4 Enters" : "was not seen in the prompt, so no Enter")}; {(clean ? "the prompt is empty again" : "it may still stand there")}");
        if (!clean && broke && typer.Sent is { Own: true, Entered: false } left) leftBehind[sessionId] = left;
        else if (!clean && Runs(sessionId)) InputGuard.Restore(sessionId);
        return NotTyped(sessionId, sent, requeue, theirs, typer.Refused ?? new NotNow(entered ? "its client does not take what is sent" : "its prompt did not take the text", Screen: typer.Stood));
    }

    /// <summary>Whether a queued run waits for its thread's limit or its screen.</summary>
    bool WaitsForClient(PendingRun run, string sessionId)
    {
        if (LimitHolds(sessionId) is { } until)
        {
            if (run.WaitedFor != "limit") TaskLog($"{run.Task.Id}: waits: its thread's provider takes nothing before {until.LocalDateTime:ddd HH:mm}");
            run.WaitedFor = "limit";
            run.WaitingSince = DateTimeOffset.Now;
            return true;
        }
        if (!elsewhere.TryGetValue(sessionId, out var seen) || !Runs(sessionId)) return false;
        if (!run.Continues && DateTimeOffset.Now - run.WaitingSince > TaskWaitLimit)
        {
            Finish(run, false, "its client did not stand at its prompt for 12 hours");
            return true;
        }
        return DateTimeOffset.Now - seen.Seen < LookAgainAfter;
    }

    /// <summary>The thread's client ended, or the thread was closed (a client Reframe starts again is neither).</summary>
    void ClientGone(string sessionId)
    {
        elsewhere.Remove(sessionId);
        if (Quitting) return;
        WentOn(sessionId);
        FirstPromptThreadEnded(sessionId);
    }

    /// <summary>The thread went on by itself or by its user, or has ended: it is not told to.</summary>
    /// <param name="at">When, if that was found out late: a word to go on from after it is for a newer turn.</param>
    void WentOn(string sessionId, DateTimeOffset? at = null)
    {
        foreach (var run in pendingRuns.Values.Where(r => r.GoesOn && r.Task.TargetThreadId == sessionId && !(r.Order > at)).ToList())
        {
            // One waiting for its turn to be typed in is not written any more.
            run.Superseded = true;
            if (!run.Busy) pendingRuns.Remove(run.Task.Id);
        }
        DropHeld(HeldMessage.Dropped(sessionId, continues: false, at ?? DateTimeOffset.MaxValue));
    }

    readonly UserTurns userTurns = new();

    /// <summary>The user sent the thread something, and its client took it: it is not told any more to go on with what it did before (#940).</summary>
    void UserSent(string sessionId)
    {
        if (!Writable) return;
        turnErrors.UserSent(sessionId);
        WentOn(sessionId);
    }

    /// <summary>The user's own words, sent at <paramref name="since"/>, are found out late to have arrived.</summary>
    void TheirsArrived(string sessionId, DateTimeOffset since)
    {
        if (!Writable || !userTurns.Arrived(sessionId, since)) return;
        turnErrors.UserSent(sessionId, since);
        WentOn(sessionId, since);
    }

    /// <summary>Whether it will be told to go on. One that got its Enter does not count: when that turn is refused too, another has to follow. Nor
    /// one that the user's own words end once they are known to have arrived.</summary>
    bool GoOnWaits(string sessionId)
    {
        var theirs = pendingRuns.Values.FirstOrDefault(r => r.Theirs && r.Unsure is { Entered: true } && r.Task.TargetThreadId == sessionId)?.Unsure!.Since;
        return pendingRuns.Values.Any(r => r.GoesOn && !r.Superseded && r.Unsure is not { Entered: true } && r.Task.TargetThreadId == sessionId && !(r.Order < theirs))
            || Held.Any(m => m.GoesOn && m.TargetId == sessionId);
    }

    /// <summary>A running thread that waits for its provider's limit to reset; also right after a start of Reframe.</summary>
    bool GoesOnLater(string sessionId) => Runs(sessionId) && (IsGemini(sessionId) && LimitedUntil(sessionId) is not null || GoOnWaits(sessionId));

    /// <summary>Until when a thread with something waiting is held by its limit; null when it goes on (<see cref="GeminiTurnErrors.Holds"/>).</summary>
    DateTimeOffset? LimitHolds(string sessionId)
    {
        turnErrors.Renewed(sessionId, QuotaOf(sessionId));
        var (until, ask) = turnErrors.Holds(sessionId, DateTimeOffset.Now);
        if (ask && IsGemini(sessionId)) _ = AskHostForLimitAsync(sessionId);
        return until;
    }

    bool IsGemini(string sessionId) => State.Sessions.GetValueOrDefault(sessionId)?.Launch.Provider == "gemini";

    /// <summary>The host keeps the refusals of Gemini's provider.</summary>
    async Task<bool> AskHostForLimitAsync(string sessionId)
    {
        if (Services is not { } services) return false;
        try
        {
            var (usage, _) = await services.QuotaAsync(null);
            if (Quota.RefusalOf(usage, "antigravity") is not { } refusal) return false;
            var before = turnErrors.LimitOf(sessionId);
            // Ended meanwhile (its user had it go on): not begun again.
            if (before is null && !refusal.Holds) return false;
            turnErrors.HostSays(sessionId, refusal);
            if (before is not null && turnErrors.LimitOf(sessionId) is null) TaskLog($"{sessionId}: its provider's limit is over");
            return refusal.Holds;
        }
        catch (Exception e)
        {
            TaskLog($"{sessionId}: the host did not tell of its provider's limit: {e.Message}");
            return false;
        }
    }

    /// <summary>Refused for its provider's limit: it goes on after the reset, and the thread that opened it is told so once.</summary>
    /// <param name="brief">Its first prompt, when that is on its way: it decides whether the thread has to be told to go on (#930).</param>
    /// <param name="tell">Whether this limit is news.</param>
    async Task LimitReachedAsync(SessionRecord record, string error, FirstBrief? brief, bool tell)
    {
        var id = record.Id;
        var turn = userTurns.Count(id);
        // Its user has sent it something else since: that turn has its own end.
        bool Old() => userTurns.Count(id) != turn;
        var goesOn = brief is null;
        // At once, so that a stop of Reframe keeps it; the time follows.
        void GoesOnThen()
        {
            if (!goesOn || Old() || !Runs(id) || GoOnWaits(id)) return;
            if (turnErrors.GoOnLater(id, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), DateTimeOffset.Now) is { } goOn) WakeRun(goOn, resume: false);
        }
        async Task WithBriefAsync()
        {
            if (brief is null) return;
            goesOn = await brief.NeedsGoOnAsync();
            GoesOnThen();
        }
        turnErrors.Looked(id, DateTimeOffset.Now);
        GoesOnThen();
        _ = WithBriefAsync();
        if (!tell) return;
        // The host writes the refusal down beside passing the Stop on.
        for (var tries = 0; tries < 3; tries++)
        {
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(1));
            // It works again, or is gone: nothing to tell.
            if (Quitting || !Runs(id) || StatusOf(id) == "busy" || Old()) return;
            if (await AskHostForLimitAsync(id)) break;
        }
        if (Old()) return;
        var opener = SidebarDrop.ShownParent(record, State.Sessions);
        if (turnErrors.LimitedUntil(id, DateTimeOffset.Now) is not { } until)
        {
            System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" was refused for its provider's limit, without a time ({error})");
            toasts?.Show(id, $"Usage limit reached: {record.Name}", "When it resets was not told.");
            if (opener is not null && FirstTold(id, opener)) _ = TypeIntoAsync(opener, GeminiTurnErrors.NoTime(record.Name ?? id, error));
            return;
        }
        System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" was refused for its provider's limit; it goes on at {until.LocalDateTime:ddd HH:mm}");
        GoesOnThen();
        toasts?.Show(id, $"Usage limit reached: {record.Name}", $"It goes on by itself at {until.LocalDateTime:ddd HH:mm}.");
        if (opener is not null) _ = TypeIntoAsync(opener, GeminiTurnErrors.Waits(record.Name ?? id, until));
    }

    /// <summary>Closes the menu that Gemini's client opens a moment after such a refusal: its first entry, which Enter chooses, opens the
    /// upgrade page. Not while the user writes in the thread.</summary>
    async Task CloseLimitMenuAsync(string sessionId)
    {
        for (var tries = 0; tries < 20 && !Quitting && Runs(sessionId); tries++)
        {
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(1));
            if (await ScreenOfAsync(sessionId) is not var (data, rows) || ClientScreen.Of(data, rows, gemini: true).At != Standing.LimitMenu) continue;
            using var hold = InputGuard.TakeNow(sessionId, out _);
            if (hold is null) continue;
            if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection || !Runs(sessionId)) return;
            var view = connection.CreateView(sessionId);
            try
            {
                await view.OpenAsync();
                var typer = TyperOf(sessionId, view);
                TaskLog($"{sessionId}: {await typer.CloseMenuAsync() ?? "the menu of its reached limit is closed"}");
            }
            catch (Exception e)
            {
                TaskLog($"{sessionId}: the menu of its reached limit was not closed: {e.Message}");
            }
            finally
            {
                view.Close();
            }
            return;
        }
    }
}
