using System.IO;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What the chat views need of the shell: the unsent messages of all threads, sending one, telling whether it arrived,
/// and a thread's model.</summary>
sealed partial class ShellController
{
    ChatDrafts? drafts;
    // The kept drafts were read, with the threads known: only then is any written or thrown away.
    bool draftsLoaded;
    static string DraftsDir => Path.Combine(App.ProfileDir, "drafts");
    DispatcherTimer? draftTimer;
    readonly HashSet<string> marked = [];
    // How each thread's transcript was when it was last looked at for a sent message.
    readonly Dictionary<string, (string Conversation, string File, long Length, DateTime At)> confirmedAt = [];
    readonly HashSet<string> confirming = [];

    public ChatDrafts Drafts
    {
        get
        {
            if (drafts is not null) return drafts;
            // A capture, or a state that could not be read: the drafts live in memory alone.
            drafts = new ChatDrafts(DraftsDir, write: (file, text) =>
            {
                if (draftsLoaded) ChatDrafts.WriteFile(file, text);
            }, log: TaskLog, post: tell => Ui.BeginInvoke(tell));
            drafts.Touched += () =>
            {
                draftTimer ??= new DispatcherTimer(TimeSpan.FromMilliseconds(200), DispatcherPriority.Background, (_, _) =>
                {
                    Drafts.WriteDue();
                    if (Drafts.NextWrite is null) draftTimer!.Stop();
                }, Ui);
                draftTimer.Start();
            };
            drafts.Wrote += id => TakenOver(id, "the user wrote in its chat view");
            drafts.Changed += (id, _) =>
            {
                if (Drafts.Marked(id) ? marked.Add(id) : marked.Remove(id)) ListChanged();
            };
            return drafts;
        }
    }

    /// <summary>The drafts kept from before, once the threads are known. A state that was set aside or is empty says nothing about
    /// which threads are gone: then none is thrown away.</summary>
    void LoadDrafts(bool whole)
    {
        if (Fixture is not null || !Writable) return;
        brokenSends = Drafts.Load(id => !whole || State.Sessions.Count == 0 || State.Sessions.ContainsKey(id));
        draftsLoaded = true;
        RetireDrafts();
        foreach (var id in State.Sessions.Keys.Where(Drafts.Marked)) marked.Add(id);
    }

    IReadOnlyList<string> brokenSends = [];

    /// <summary>The sessions a message was being written into when Reframe stopped: their prompts may hold it without its Enter, so they
    /// count as holding a text of yours until it is sent, cleared or seen gone.</summary>
    void HoldBrokenSends()
    {
        foreach (var id in brokenSends.Where(id => HostSessions.TryGetValue(id, out var hosted) && hosted.ExitCode is null)) InputGuard.Restore(id);
        brokenSends = [];
    }

    /// <summary>The drafts of threads that were deleted or archived go with them, at every save and at the end.</summary>
    void RetireDrafts()
    {
        if (draftsLoaded) Drafts.Keep(State.Sessions.Keys);
    }

    /// <summary>Every few seconds: messages on their way are looked for, and drafts of threads that are gone go too.</summary>
    void SweepDrafts()
    {
        if (!draftsLoaded || Quitting) return;
        RetireDrafts();
        foreach (var id in Drafts.Ids.Where(Drafts.AnyWaiting).ToList()) _ = ConfirmChatAsync(id);
        Drafts.Expire();
        _ = CleanDropsAsync();
    }

    // ---------- sending ----------

    /// <summary>Sends a message you wrote in the chat view. False when it is not even tried; else the drafts tell what becomes of
    /// it, also that nothing was written and why.</summary>
    /// <param name="images">The files of its images, which go before the text.</param>
    public bool SendChat(string sessionId, string text, IReadOnlyList<string> images)
    {
        if (Quitting || !State.Sessions.TryGetValue(sessionId, out var record) || Drafts.Of(sessionId).Waiting.Any(w => w.State == WaitingState.Writing)) return false;
        var typed = TypedWithPaths(record, text, images);
        var (waiting, kept) = Drafts.Begin(sessionId, record.ClaudeSessionId, text, images, typed);
        _ = SendChatAsync(sessionId, waiting, kept, typed ?? text, typed is null ? images : []);
        return true;
    }

    async Task SendChatAsync(string sessionId, string waiting, Task<bool> kept, string text, IReadOnlyList<string> images)
    {
        // Nothing goes to the session before the message is on the disk: a crash on the way must not lose it.
        var (outcome, error) = await kept ? await TypeOnceAsync(sessionId, waiting, text, images)
            : (SendOutcome.NotWritten, "Reframe could not save it on this computer first, so it did not send it.");
        TaskLog($"chat: {text.Length} characters{(images.Count > 0 ? $" and {images.Count} image(s)" : "")} to {sessionId}: {outcome}{(outcome == SendOutcome.Written ? "" : ": " + error)}");
        Drafts.End(sessionId, waiting, outcome, outcome == SendOutcome.Written ? null : error);
        // What was seen while it was written is looked at again.
        confirmedAt.Remove(sessionId);
        _ = ConfirmChatAsync(sessionId);
    }

    /// <summary>Why the session can take no message of yours now, or null.</summary>
    internal string? TakesNoMessage(string sessionId)
    {
        if (Quitting) return "Reframe is stopping.";
        if (!Runs(sessionId)) return "The session is not running.";
        // Not one whose first prompt only waits for the kept messages: that can last.
        if (clientMoving.Contains(sessionId) || firstPrompts.TryGetValue(sessionId, out var first) && (first.Giving || !first.Due)) return "The session is still starting.";
        return StatusOf(sessionId) switch
        {
            "starting" => "The session is still starting.",
            "waiting" => "The session asks something in its terminal, and a message would answer that. Answer it there first.",
            "busy" when State.Sessions[sessionId].Launch.Provider == "gemini" => "Gemini's client takes no message while it works. Send it when it has finished.",
            _ => null,
        };
    }

    /// <summary>Takes the session's prompt for a message of yours, or tells why not: it holds a text you have not sent, or another
    /// message is being typed in. At once, but for a prompt the keys say holds something and its screen shows empty: that is
    /// looked at again <see cref="InputGuard.LookAgain"/> later, and not before your last key is drawn (<see cref="PromptSettled"/>).</summary>
    async Task<(IDisposable? Hold, InputGuard.Blocked Why)> TakePromptAsync(string sessionId)
    {
        var hold = InputGuard.TakeNow(sessionId, out var why);
        // The keys can say so of an empty prompt: its screen decides.
        if (why == InputGuard.Blocked.Unsent && await InputGuard.FreeIfEmptyAsync(sessionId, PromptIsEmptyAsync, PromptSettled)) hold = InputGuard.TakeNow(sessionId, out why);
        return (hold, why);
    }

    /// <summary>Until its provider takes requests again, or is signed in again, a message stays in the box: sent, it would only be refused (#941,
    /// #996). Commands go in. The host is asked first, as a limit can end early.</summary>
    async Task<string?> LimitForChatAsync(string sessionId, string text)
    {
        if (text.StartsWith('/')) return null;
        if (SignedOutOf(sessionId) is { } lost) return $"{lost}, so it was not sent. Sign in, then send it again.";
        if (LimitedUntil(sessionId) is null) return null;
        if (IsGemini(sessionId)) await AskHostForLimitAsync(sessionId);
        return LimitedUntil(sessionId) is not { } until ? null
            : $"Its provider's usage limit is reached until {until.LocalDateTime.ToString("ddd HH:mm", System.Globalization.CultureInfo.InvariantCulture)}, so it was not sent. Send it after that. In the session's terminal you can still try.";
    }

    /// <summary>Whether your message may go in now that so many of its images are there: null, or why not, with the time of a limit
    /// (<see cref="PromptTyper.ReadyAsync"/>).</summary>
    async Task<string?> NotNowForChatAsync(string sessionId, string text, PromptTyper typer, int images)
    {
        for (var again = false; ; again = true)
        {
            if (await typer.ReadyAsync(new SentText(text, images), images) is not { } no) return null;
            LogScreen(sessionId, no.Screen);
            if (await LimitForChatAsync(sessionId, text) is { } limit) return limit;
            // The host says that the limit has ended: once more.
            if (no.Until is null || again) return $"Nothing was typed, as {no.Why}. Look in its terminal, then try again.";
        }
    }

    /// <summary>Types your message into the session through a view of its own: its images, each seen taken as one, then the text as one
    /// paste, then Enter, each only after a look that shows all of the message and nothing else (#926, #928). Nothing is written
    /// while its prompt holds something you have not sent, which that Enter would send too. A quit waits until the Enter is in.
    /// A message whose Enter may be missing can be in the prompt: nothing else is written there until it is sent, cleared or seen gone.</summary>
    async Task<(SendOutcome, string)> TypeOnceAsync(string sessionId, string waiting, string text, IReadOnlyList<string> images)
    {
        if (TakesNoMessage(sessionId) is { } early) return (SendOutcome.NotWritten, early);
        if (await LimitForChatAsync(sessionId, text) is { } limit) return (SendOutcome.NotWritten, limit);
        var (hold, why) = await TakePromptAsync(sessionId);
        if (hold is null)
            return (SendOutcome.NotWritten, why == InputGuard.Blocked.Busy ? "Reframe is typing another message into the session. Try again in a moment."
                : "The session's terminal holds a text that you have not sent. Send it there or clear it (Ctrl+U), then try again.");
        using (hold)
        {
            if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection) return (SendOutcome.NotWritten, "The session's terminal could not be reached.");
            var view = connection.CreateView(sessionId);
            var (began, entered, writing, left, released) = (false, false, false, false, false);
            const string Partly = " Part of it may still stand in the session's terminal: clear it there (Ctrl+U) before you send again.";
            try
            {
                await view.OpenAsync();
                if (TakesNoMessage(sessionId) is { } late) return (SendOutcome.NotWritten, late);
                if (!view.Connected) return (SendOutcome.NotWritten, "The session's terminal could not be reached.");
                // Found in the conversation already, or settled by you: no more keys for it.
                // A pause ends with your message; one that comes after that holds it, as it does every other (#1015).
                var typer = TyperOf(sessionId, view, () => !Drafts.Of(sessionId).Waiting.Exists(w => w.Id == waiting) ? "it does not wait any more"
                    : released && PauseHolds(sessionId, text) ? "its thread is paused" : null);
                if (await NotNowForChatAsync(sessionId, text, typer, 0) is { } no) return (SendOutcome.NotWritten, no);
                SeenEmpty(sessionId);
                if (TakesNoMessage(sessionId) is { } changed) return (SendOutcome.NotWritten, changed);
                writesBeforeEnter++;
                writing = true;
                if (images.Count > 0)
                {
                    left = true;
                    (var refused, left) = await PutImagesAsync(sessionId, view, images, typer, n => NotNowForChatAsync(sessionId, text, typer, n),
                        () => typer.MayGo(new SentText(text, images.Count)) is { } not ? $"It was not sent, as {not.Why}." : null);
                    if (refused is not null) return (SendOutcome.NotWritten, refused + (left ? Partly : ""));
                    // From here on its prompt holds the images.
                    left = true;
                }
                chatSentAt[sessionId] = DateTimeOffset.Now;
                TakenOver(sessionId, "the user wrote to it in the chat view");
                SetPaused(sessionId, false, "the user wrote to it in the chat view");
                released = began = true;
                Drafts.Dispatch(sessionId, waiting, State.Sessions[sessionId].ClaudeSessionId);
                var sent = new SentText(text, images.Count);
                var went = await typer.PasteAsync(sent) is null;
                // A write that failed closes the connection and says nothing.
                if (!view.Connected) return (SendOutcome.Uncertain, "The connection to the session broke while the message was written.");
                if (went) await Task.Delay(TimeSpan.FromMilliseconds(300 + Math.Min(text.Length / 20, 1200)));
                var became = went && await typer.SeenAsync(sent) ? await EnterChatAsync(sessionId, sent, typer, () =>
                {
                    (entered, writing) = (true, false);
                    WriteEntered();
                }) : Delivery.NotSeen;
                if (became == Delivery.Taken) return (SendOutcome.Written, "");
                if (!view.Connected) return (SendOutcome.Uncertain, "The connection to the session broke while the message was sent.");
                if (became == Delivery.Unsure) return (SendOutcome.Uncertain, "It was typed in, but the session's terminal did not show that it was sent. Look there before you send it again.");
                LogScreen(sessionId, typer.Stood);
                // Taken out, images and all.
                var clean = await typer.TakeOutAsync();
                if (clean) SeenEmpty(sessionId);
                if (became == Delivery.Still)
                {
                    // Taken after all, late. A message that is gone without a proof, or that could not be cleared, is looked for (#929).
                    if (sent.NeedsProof ? await ArrivedAsync(sessionId, typer.Sent!) : clean && !typer.TookOut)
                    {
                        if (sent.NeedsProof) TheirsTaken(sessionId);
                        return (SendOutcome.Written, "");
                    }
                    if (sent.NeedsProof && !(clean && typer.TookOut)) return (SendOutcome.Uncertain, "It was typed in, but the session's terminal did not show that it was sent. Look there before you send it again.");
                }
                entered = false;
                left = began = !clean;
                userTurns.NotTheirs(sessionId);
                return (SendOutcome.NotWritten, (await LimitForChatAsync(sessionId, text) is { } reached ? reached : typer.Refused is { } refusal ? $"It was not sent, as {refusal.Why}." : became == Delivery.Still ? "The session did not take the message." : "The session's prompt did not show the whole message, so it was not sent.") + (left ? Partly : ""));
            }
            catch (Exception e)
            {
                return (began || entered ? SendOutcome.Uncertain : SendOutcome.NotWritten, e.Message);
            }
            finally
            {
                if ((began || left) && !entered && Runs(sessionId)) InputGuard.Restore(sessionId);
                if (writing) WriteEntered();
                view.Close();
            }
        }
    }

    /// <summary>Enter for a message of yours that stands in the prompt, and what became of it.</summary>
    async Task<Delivery> EnterChatAsync(string sessionId, SentText sent, PromptTyper typer, System.Action entered)
    {
        var wait = new SubmitWait(sent, new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously), StatusOf(sessionId) == "idle" && IsGemini(sessionId), typer);
        submitWaits[sessionId] = wait;
        try
        {
            var became = await typer.EnterAsync(sent, wait.Taken.Task, () =>
            {
                entered();
                if (sent.NeedsProof) _ = LookForAsync(sessionId, wait);
                userTurns.Entered(sessionId, DateTimeOffset.Now);
                InputGuard.NoteSent(sessionId);
                idleClock.Used(sessionId, DateTimeOffset.Now);
            });
            if (became == Delivery.Taken && !sent.IsCommand) TheirsTaken(sessionId);
            return became;
        }
        finally
        {
            if (submitWaits.GetValueOrDefault(sessionId) == wait) submitWaits.Remove(sessionId);
        }
    }

    /// <summary>Looks in the conversation's own record for the messages sent to it. That the session turned busy proves nothing:
    /// another prompt may have started it.</summary>
    async Task ConfirmChatAsync(string sessionId)
    {
        if (!Drafts.AnyWaiting(sessionId) || !State.Sessions.TryGetValue(sessionId, out var record) || !confirming.Add(sessionId)) return;
        var (conversation, gemini, known) = (record.ClaudeSessionId, record.Launch.Provider == "gemini", confirmedAt.GetValueOrDefault(sessionId));
        var oldest = Drafts.Of(sessionId).Waiting.Where(w => w.State != WaitingState.NotWritten).Min(w => w.At);
        try
        {
            var read = await Task.Run(() =>
            {
                if ((gemini ? Antigravity.TranscriptFile(conversation) : FindTranscript(conversation)) is not { } file) return default;
                var looked = (conversation, file, TranscriptHistory.Length(file), File.GetLastWriteTimeUtc(file));
                if (looked == known) return default;
                var model = ReadBackTo(file, looked.Item3, oldest);
                return (Looked: looked, Records: ChatDrafts.RecordsOf(model.Items), Queued: model.Queued);
            });
            if (read.Records is null) return;
            confirmedAt[sessionId] = read.Looked;
            var unsure = Drafts.Of(sessionId).Waiting.Where(w => w.State == WaitingState.Uncertain && !w.Text.StartsWith('/')).ToList();
            Drafts.Seen(sessionId, conversation, read.Records, read.Queued);
            // Your own words, found out late to have arrived.
            var open = Drafts.Of(sessionId).Waiting;
            if (unsure.Where(w => !open.Contains(w)).Select(w => (DateTimeOffset?)w.At).Max() is { } sentAt) TheirsArrived(sessionId, sentAt);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"chat: the conversation of {sessionId} could not be read: {e.Message}");
        }
        finally
        {
            confirming.Remove(sessionId);
            if (!Drafts.AnyWaiting(sessionId)) confirmedAt.Remove(sessionId);
        }
    }

    // ---------- the model ----------

    /// <summary>The thread's model and effort in words, and the ones it changes to until its client shows them.</summary>
    public ThreadModelChange.InWords ChatModelOf(string sessionId)
    {
        var launch = State.Sessions.GetValueOrDefault(sessionId)?.Launch;
        var change = modelChanges.GetValueOrDefault(sessionId);
        var live = ModelInUseOf(sessionId);
        return change is { Reached: true } ? ThreadModelChange.Show(launch?.Provider, (launch?.Model, launch?.Effort), null, null, true, null)
            : ThreadModelChange.Show(launch?.Provider, (launch?.Model, launch?.Effort), live, change is null ? null : (change.OldModel, change.OldEffort), change is { Applied: true }, change?.Failed);
    }

    /// <summary>Another model or effort for the thread, picked in its chat view: as set_thread_model does it. Why not, or null.</summary>
    public string? ChooseModel(string sessionId, string? model, string? effort)
    {
        if (!Writable || !State.Sessions.TryGetValue(sessionId, out var record)) return "Reframe is watching read-only.";
        var (newModel, newEffort, refusal) = ThreadModelChange.Check(record.Launch.Provider ?? "chatgpt", model, effort, ModelCatalog.Current);
        if (refusal is not null) return refusal;
        TaskLog($"model: {sessionId}, in its chat view: {ChangeModel(record, "", record.Name ?? sessionId, newModel, newEffort)}");
        return null;
    }
}
