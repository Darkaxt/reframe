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
    DispatcherTimer? draftTimer;
    readonly HashSet<string> marked = [];
    // How long each transcript was when it was last looked at for a sent message.
    readonly Dictionary<string, long> confirmedAt = [];
    readonly HashSet<string> confirming = [];

    public ChatDrafts Drafts
    {
        get
        {
            if (drafts is not null) return drafts;
            // A capture, or a state that could not be read: the drafts live in memory alone.
            drafts = new ChatDrafts(Path.Combine(App.ProfileDir, "drafts"), write: (file, text) =>
            {
                if (draftsLoaded) ChatDrafts.WriteFile(file, text);
            }, log: TaskLog);
            drafts.Touched += () =>
            {
                draftTimer ??= new DispatcherTimer(TimeSpan.FromMilliseconds(200), DispatcherPriority.Background, (_, _) =>
                {
                    Drafts.WriteDue();
                    if (Drafts.NextWrite is null) draftTimer!.Stop();
                }, Ui);
                draftTimer.Start();
            };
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
        Drafts.Load(id => !whole || State.Sessions.Count == 0 || State.Sessions.ContainsKey(id));
        draftsLoaded = true;
        foreach (var id in State.Sessions.Keys.Where(Drafts.Marked)) marked.Add(id);
    }

    /// <summary>Every few seconds: messages on their way are looked for, and drafts of threads that are gone go too.</summary>
    void SweepDrafts()
    {
        if (!draftsLoaded || Quitting) return;
        foreach (var id in Drafts.Ids.Where(id => !State.Sessions.ContainsKey(id)).ToList()) Drafts.Retire(id);
        foreach (var id in Drafts.Ids.Where(Drafts.AnyWaiting).ToList()) _ = ConfirmChatAsync(id);
        Drafts.Expire();
    }

    // ---------- sending ----------

    /// <summary>Sends a message you wrote in the chat view, typed into the running thread as Reframe's own messages are. False
    /// when nothing can be written just now; else the drafts tell what becomes of it.</summary>
    public bool SendChat(string sessionId, string text, HostTerminalConnection? own)
    {
        if (Quitting || !State.Sessions.TryGetValue(sessionId, out var record) || InputGuard.Held(sessionId)
            || Drafts.Of(sessionId).Waiting.Any(w => w.State == WaitingState.Writing))
        {
            TaskLog($"chat: {text.Length} characters to {sessionId} not sent: {(Quitting ? "the shell stops" : "a message is being typed into it")}");
            return false;
        }
        _ = SendChatAsync(sessionId, Drafts.Begin(sessionId, record.ClaudeSessionId, text), text, own);
        return true;
    }

    async System.Threading.Tasks.Task SendChatAsync(string sessionId, string waiting, string text, HostTerminalConnection? own)
    {
        var (outcome, error) = (SendOutcome.NotWritten, "The session is not running.");
        if (Runs(sessionId))
        {
            chatSentAt[sessionId] = DateTimeOffset.Now;
            TakenOver(sessionId);
            SetPaused(sessionId, false, "the user wrote to it in the chat view");
            (outcome, error) = own is not null && ConnectionOf(sessionId) is { IsOpen: true } ? await TypeInTileAsync(sessionId, text, own) : await TypeInViewAsync(sessionId, text);
        }
        TaskLog($"chat: {text.Length} characters to {sessionId}: {outcome}");
        Drafts.End(sessionId, waiting, outcome, outcome == SendOutcome.Written ? null : error);
        _ = ConfirmChatAsync(sessionId);
    }

    /// <summary>Through the tile's own terminal connection, as the keys you type go (a paste, then Enter). A quit waits until the
    /// Enter is written, as for any message being written.</summary>
    async System.Threading.Tasks.Task<(SendOutcome, string)> TypeInTileAsync(string sessionId, string text, HostTerminalConnection own)
    {
        writesBeforeEnter++;
        try
        {
            await own.PasteAsync(text);
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromMilliseconds(300));
            await own.WriteInputAsync("\r");
            return (SendOutcome.Written, "");
        }
        catch (Exception e)
        {
            TaskLog($"chat: writing to {sessionId} failed: {e.Message}");
            return (SendOutcome.Uncertain, e.Message);
        }
        finally
        {
            WriteEntered();
        }
    }

    async System.Threading.Tasks.Task<(SendOutcome, string)> TypeInViewAsync(string sessionId, string text)
    {
        var began = false;
        var typed = await TypeInAsync(sessionId, text, queued: false, writing: () => began = true);
        return typed == Typed.Yes ? (SendOutcome.Written, "") : began ? (SendOutcome.Uncertain, "The session did not take it.") : (SendOutcome.NotWritten, "The session's terminal could not be reached.");
    }

    /// <summary>Looks in the conversation's own record for the messages sent to it. That the session turned busy proves nothing:
    /// another prompt may have started it.</summary>
    async System.Threading.Tasks.Task ConfirmChatAsync(string sessionId)
    {
        const int Most = 4 * 1024 * 1024;
        if (!Drafts.AnyWaiting(sessionId) || !State.Sessions.TryGetValue(sessionId, out var record) || !confirming.Add(sessionId)) return;
        var (conversation, gemini, known) = (record.ClaudeSessionId, record.Launch.Provider == "gemini", confirmedAt.GetValueOrDefault(sessionId, -1));
        try
        {
            var read = await System.Threading.Tasks.Task.Run(() =>
            {
                if ((gemini ? Antigravity.TranscriptFile(conversation) : FindTranscript(conversation)) is not { } file) return default;
                var length = new FileInfo(file).Length;
                if (length == known) return default;
                var whole = TranscriptHistory.Length(file);
                var model = new TranscriptModel();
                model.Append(TranscriptReader.ReadRange(file, Math.Max(0, whole - Most), whole));
                return (Length: length, Records: ChatDrafts.RecordsOf(model.Items), Queued: model.Queued.Select(q => q.Text).ToList());
            });
            if (read.Records is null) return;
            confirmedAt[sessionId] = read.Length;
            Drafts.Seen(sessionId, conversation, read.Records, read.Queued);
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

    /// <summary>The thread's model and effort in words, and the ones it changes to when they have not reached the session.</summary>
    public (string Now, string? Next) ChatModelOf(string sessionId)
    {
        var launch = State.Sessions.GetValueOrDefault(sessionId)?.Launch;
        static string Words(string? model, string? effort) => ModelNames.Label(model) is var name && effort is { Length: > 0 } ? $"{(name == "Default" ? "Default model" : name)} · {effort}" : name == "Default" ? "Default model" : name;
        var chosen = Words(launch?.Provider == "gemini" && launch.Model is { } id ? ModelNames.GeminiFamily(id) : launch?.Model, launch?.Effort);
        var change = modelChanges.GetValueOrDefault(sessionId);
        // Told to the client already: what it reported last is from before.
        if (change is { Applied: true }) return (chosen, null);
        var now = ModelInUseOf(sessionId) is { Model: { } live } used ? $"{live}{((used.Effort ?? change?.OldEffort ?? launch?.Effort) is { Length: > 0 } effort ? " · " + effort : "")}"
            : change is not null ? Words(change.OldModel, change.OldEffort) : chosen;
        return (now, change is null ? null : chosen);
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
