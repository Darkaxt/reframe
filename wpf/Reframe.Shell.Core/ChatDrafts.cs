using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>The unsent messages of all threads: one per thread, whatever window shows it, each in a file of its own. Used from
/// the UI thread; the files are written by workers, one after another for one thread and apart for each. A draft counts as
/// unwritten until its write is done, and one that was retired is never written late.</summary>
public sealed partial class ChatDrafts
{
    static readonly TimeSpan Quiet = TimeSpan.FromMilliseconds(500), Longest = TimeSpan.FromSeconds(1), Pause = TimeSpan.FromSeconds(3), Patience = TimeSpan.FromMinutes(2);
    const string Aside = ".unreadable";
    readonly string folder;
    readonly Func<DateTimeOffset> now;
    readonly Action<string, string?> write;
    readonly Action<string> log;
    readonly Action<Action> post;
    readonly Dictionary<string, ChatDraft> drafts = new(StringComparer.Ordinal);

    /// <summary>What of a draft is not on the disk: since when, until when, and whether a write of it is on its way.</summary>
    sealed class Change
    {
        public DateTimeOffset First, Last, NotBefore;
        /// <summary>The first change after the write on its way was asked for.</summary>
        public DateTimeOffset? Since;
        public long Version, Asked = -1;
        public int Flying;
    }

    // Shared with the workers.
    readonly object gate = new();
    readonly Dictionary<string, Change> changes = new(StringComparer.Ordinal);
    readonly Dictionary<string, Task<bool>> writers = new(StringComparer.Ordinal);
    // How often each thread was retired: a write asked for before that is not made.
    readonly Dictionary<string, int> lives = new(StringComparer.Ordinal);
    // The files that could not be read (kept beside the new one), and the drafts whose last write failed.
    readonly HashSet<string> unreadable = new(StringComparer.Ordinal), unsaved = new(StringComparer.Ordinal);

    /// <summary>A thread's draft changed; the source is what changed it (a box does not need its own edits back).</summary>
    public event Action<string, object?>? Changed;

    /// <summary>You wrote or put a text of yours in a thread's box, or took one out: at every edit. Not a message only recalled.</summary>
    public event Action<string>? Wrote;

    /// <summary>Something waits to be written (<see cref="NextWrite"/>).</summary>
    public event Action? Touched;

    public IReadOnlyCollection<string> Ids => drafts.Keys;

    /// <param name="post">Runs something on the UI thread, for a worker that has something to tell.</param>
    public ChatDrafts(string folder, Func<DateTimeOffset>? now = null, Action<string, string?>? write = null, Action<string>? log = null, Action<Action>? post = null)
    {
        this.folder = folder;
        this.now = now ?? (() => DateTimeOffset.UtcNow);
        this.write = write ?? WriteFile;
        this.log = log ?? (_ => { });
        this.post = post ?? (tell => tell());
    }

    string FileOf(string id) => Path.Combine(folder, id + ".json");

    /// <summary>Reads the kept drafts. Only after the threads were loaded: a file of a thread that is no more goes. One that cannot
    /// be read stays, and is moved aside before anything is written in its place. Tells the threads into which a message was being
    /// written when Reframe stopped.</summary>
    public IReadOnlyList<string> Load(Func<string, bool> known)
    {
        List<string> files, aside, broken = [];
        try
        {
            if (!Directory.Exists(folder)) return broken;
            (files, aside) = ([.. Directory.EnumerateFiles(folder, "*.json")], [.. Directory.EnumerateFiles(folder, "*" + Aside)]);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            log($"the unsent messages could not be read: {e.Message}");
            return broken;
        }
        foreach (var file in aside)
            if (!known(Path.GetFileNameWithoutExtension(file).Split('~')[0])) Gone(file);
        foreach (var file in files)
        {
            var id = Path.GetFileNameWithoutExtension(file);
            if (!known(id))
            {
                Gone(file);
                continue;
            }
            try
            {
                if (JsonSerializer.Deserialize<ChatDraft>(File.ReadAllText(file)) is not { Whole: true } draft) throw new JsonException("a part of it is missing");
                // Reframe stopped while it was written: whether it went in is not known.
                foreach (var waiting in draft.Waiting.Where(w => w.State == WaitingState.Writing))
                {
                    waiting.State = WaitingState.Uncertain;
                    // Whether it had left is not known either: nothing there is so far shows that it arrived.
                    if (!waiting.Dispatched) waiting.At = now();
                    broken.Add(id);
                }
                foreach (var waiting in draft.Waiting.Where(w => w.State != WaitingState.NotWritten)) draft.Clear(waiting);
                drafts[id] = draft;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or NotSupportedException)
            {
                log($"the unsent message of {id} could not be read: {e.Message}");
                lock (gate) unreadable.Add(id);
            }
        }
        return broken;
    }

    // The threads there were since the start.
    readonly HashSet<string> threads = new(StringComparer.Ordinal);

    /// <summary>The threads there are now. One that was there before was deleted or archived: its draft goes with it, also one that
    /// could not be read.</summary>
    public void Keep(ICollection<string> now)
    {
        foreach (var id in threads.Where(id => !now.Contains(id)).ToList())
        {
            threads.Remove(id);
            Retire(id);
        }
        threads.UnionWith(now);
    }

    void Gone(string file)
    {
        try
        {
            File.Delete(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            log($"the unsent message of a thread that is gone was not deleted: {e.Message}");
        }
    }

    public ChatDraft Of(string id) => drafts.GetValueOrDefault(id) ?? new ChatDraft();

    /// <summary>Whether the thread holds something of yours: a message not sent, or one not known to have arrived.</summary>
    public bool Holds(string id) => drafts.TryGetValue(id, out var d) && (d.Unsent || d.Waiting.Count > 0);

    /// <summary>Whether it shows a mark: a message not sent, or a send that needs a look.</summary>
    public bool Marked(string id) => drafts.TryGetValue(id, out var d)
        && (d.Unsent || d.Waiting.Any(w => w.State is WaitingState.Uncertain or WaitingState.NotWritten));

    public bool AnyWaiting(string id) => drafts.TryGetValue(id, out var d) && d.Waiting.Any(w => w.State != WaitingState.NotWritten);

    /// <summary>Whether what you write there could not be saved on the disk the last time.</summary>
    public bool Unsaved(string id)
    {
        lock (gate) return unsaved.Contains(id);
    }

    ChatDraft Mine(string id) => drafts.TryGetValue(id, out var d) ? d : drafts[id] = new ChatDraft();

    // ---------- writing ----------

    public void Edit(string id, string text, int caret, object? source = null)
    {
        var draft = Of(id);
        if (draft.Text == text)
        {
            if (draft.Caret != caret && drafts.ContainsKey(id))
            {
                draft.Caret = caret;
                Touch(id);
            }
            return;
        }
        var (mine, had) = (Mine(id), draft.Unsent);
        mine.Write(text, caret);
        Told(id, source);
        if (had || mine.Unsent) Wrote?.Invoke(id);
    }

    /// <summary>Files whose paths were just put in the text by a button, a paste or a drop.</summary>
    public void Added(string id, IEnumerable<string> files)
    {
        var draft = Mine(id);
        draft.Files.AddRange(files.Where(f => !draft.Files.Contains(f) && draft.Text.Contains(f, StringComparison.OrdinalIgnoreCase)));
        Touch(id);
    }

    /// <summary>Images for the message, after the ones it has. One it has already is not added again.</summary>
    public void Attach(string id, IEnumerable<string> files)
    {
        var had = Of(id).Images;
        Show(id, [.. had, .. files.Where(f => !had.Contains(f, StringComparer.OrdinalIgnoreCase)).Distinct(StringComparer.OrdinalIgnoreCase)]);
    }

    /// <summary>Takes an image out of the message.</summary>
    public void Detach(string id, string file) => Show(id, [.. Of(id).Images.Where(f => f != file)]);

    /// <summary>Removes one attachment by its position, keeping any other occurrence of the same path.</summary>
    public void DetachAt(string id, int index)
    {
        var list = Of(id).Images;
        if ((uint)index >= (uint)list.Count) return;
        Show(id, [.. list.Where((_, i) => i != index)]);
    }

    void Show(string id, List<string> images)
    {
        if (images.SequenceEqual(Of(id).Images)) return;
        var mine = Mine(id);
        var had = mine.Unsent;
        mine.Show(images);
        Told(id, null);
        if (had || mine.Unsent) Wrote?.Invoke(id);
    }

    /// <summary>All drafts as text: which files they need can be read from it.</summary>
    public string Everything() => JsonSerializer.Serialize(drafts.Values);

    /// <summary>The conversation the thread is in now: what was recalled from another one leaves the box
    /// (<see cref="ChatDraft.Rebase"/>). True when that changed the draft.</summary>
    public bool In(string id, string conversation)
    {
        if (conversation.Length == 0 || !drafts.TryGetValue(id, out var draft) || !draft.Rebase(conversation)) return false;
        Told(id, null);
        return true;
    }

    /// <summary>One step through the messages of a conversation ("": not known which); false when nothing changed.</summary>
    bool Step(string id, string conversation, Func<ChatDraft, bool> step)
    {
        var draft = Of(id);
        var moved = conversation.Length > 0 && draft.Rebase(conversation);
        if (!step(draft) && !moved) return false;
        if (draft.Walk is { } walk && conversation.Length > 0) walk.Conversation = conversation;
        drafts[id] = draft;
        Told(id, null);
        return true;
    }

    /// <summary>Up: the message sent before. False when there is none.</summary>
    public bool Up(string id, IReadOnlyList<SentMessage> sent, string conversation = "") => Step(id, conversation, d => d.Up(sent));

    /// <summary>Down: the next newer one, and after the newest what you were writing.</summary>
    public bool Down(string id, IReadOnlyList<SentMessage> sent, string conversation = "") => Step(id, conversation, d => d.Down(sent));

    /// <summary>Puts a text in the box (<see cref="ChatDraft.Put"/>).</summary>
    public void Put(string id, string text, IReadOnlyList<SentMessage>? sent = null, bool mine = false, string conversation = "", IReadOnlyList<string>? images = null)
    {
        Step(id, conversation, d =>
        {
            d.Put(text, mine, sent ?? [], images);
            return true;
        });
        if (Of(id).Unsent) Wrote?.Invoke(id);
    }

    // ---------- sending ----------

    /// <summary>A send begins. Nothing may go to the session before <c>Kept</c> says that the message is on the disk.</summary>
    /// <param name="typed">The text as it is typed in, when the images go as paths in it.</param>
    public (string Id, Task<bool> Kept) Begin(string id, string conversation, string text, IReadOnlyList<string>? images = null, string? typed = null)
    {
        var draft = Mine(id);
        images ??= [];
        var mine = Sendable(draft.Text) == text && draft.Images.SequenceEqual(images);
        var waiting = new WaitingMessage
        {
            Id = Guid.NewGuid().ToString("N"), Text = text, Images = [.. images], Typed = typed, Conversation = conversation, At = now(), State = WaitingState.Writing,
            Revision = mine ? draft.Revision : -1, From = mine ? draft.Walk?.Key ?? "" : "",
        };
        draft.Waiting.RemoveAll(w => w.State == WaitingState.NotWritten && w.Text == text && w.Images.SequenceEqual(images));
        draft.Waiting.Add(waiting);
        Touch(id);
        var kept = Write(id);
        Changed?.Invoke(id, null);
        return (waiting.Id, kept);
    }

    /// <summary>The message goes to the session now, in the conversation it has now: from here on a record there can be it.</summary>
    public void Dispatch(string id, string waitingId, string conversation)
    {
        if (!drafts.TryGetValue(id, out var draft) || draft.Waiting.Find(w => w.Id == waitingId) is not { } waiting) return;
        (waiting.Dispatched, waiting.Conversation, waiting.At) = (true, conversation, now());
        Touch(id);
        Write(id);
    }

    /// <summary>How the send went. The box is emptied only of the message that was sent. That nothing was written is certain, whatever
    /// was seen meanwhile.</summary>
    public void End(string id, string waitingId, SendOutcome outcome, string? error = null)
    {
        if (!drafts.TryGetValue(id, out var draft) || draft.Waiting.Find(w => w.Id == waitingId) is not { } waiting) return;
        if (outcome == SendOutcome.NotWritten) waiting.State = WaitingState.NotWritten;
        else if (waiting.State == WaitingState.Writing) waiting.State = outcome == SendOutcome.Written ? WaitingState.Written : WaitingState.Uncertain;
        waiting.Error = error;
        if (outcome != SendOutcome.NotWritten) draft.Clear(waiting);
        Told(id, null);
    }

    /// <summary>The thread's client gave the conversation, which had only a name of Reframe's, its own: messages on their way are looked
    /// for in that one. A walk is not taken along (<see cref="In"/>): one with messages is of a conversation that was begun.</summary>
    public void Moved(string id, string from, string to)
    {
        if (!drafts.TryGetValue(id, out var draft)) return;
        foreach (var waiting in draft.Waiting.Where(w => w.Conversation == from)) waiting.Conversation = to;
        Touch(id);
    }

    /// <summary>A message without its record for two minutes may not have arrived.</summary>
    public void Expire()
    {
        foreach (var (id, draft) in drafts.ToList())
        {
            var late = draft.Waiting.Where(w => w.State == WaitingState.Written && now() - w.At > Patience).ToList();
            foreach (var waiting in late) waiting.State = WaitingState.Uncertain;
            if (late.Count > 0) Told(id, null);
            if (draft.Claimed.Count > 0) Forget(id, draft);
        }
    }

    /// <summary>You settle a message yourself: it goes from the list, or back in the box.</summary>
    public void Settle(string id, string waitingId, bool putBack, IReadOnlyList<SentMessage>? sent = null, string conversation = "")
    {
        if (!drafts.TryGetValue(id, out var draft) || draft.Waiting.Find(w => w.Id == waitingId) is not { } waiting) return;
        draft.Waiting.Remove(waiting);
        if (putBack && (Sendable(draft.Text) != waiting.Text || !draft.Images.SequenceEqual(waiting.Images))) Put(id, waiting.Text, sent, mine: true, conversation, waiting.Images);
        else Told(id, null);
    }

    // ---------- the files ----------

    void Told(string id, object? source)
    {
        Touch(id);
        Changed?.Invoke(id, source);
    }

    void Touch(string id)
    {
        var at = now();
        lock (gate)
        {
            if (!changes.TryGetValue(id, out var change)) changes[id] = change = new Change { First = at };
            else if (change.Flying > 0) change.Since ??= at;
            change.Last = at;
            change.Version++;
        }
        Touched?.Invoke();
    }

    /// <summary>When the next write is due: half a second after the last key, a second after the first at the latest. Null when
    /// everything is on the disk.</summary>
    public DateTimeOffset? NextWrite
    {
        get
        {
            lock (gate) return changes.Count == 0 ? null : changes.Values.Min(Due);
        }
    }

    static DateTimeOffset Due(Change c)
    {
        if (c.Flying > 0) return DateTimeOffset.MaxValue;
        var due = c.Last + Quiet < c.First + Longest ? c.Last + Quiet : c.First + Longest;
        return due > c.NotBefore ? due : c.NotBefore;
    }

    /// <summary>Writes the drafts that are due, or all of them.</summary>
    public void WriteDue(bool all = false)
    {
        var at = now();
        List<string> due;
        lock (gate) due = [.. changes.Where(c => all ? c.Value.Flying == 0 || c.Value.Asked != c.Value.Version : Due(c.Value) <= at).Select(c => c.Key)];
        foreach (var id in due) Write(id);
    }

    /// <summary>Asks for a write of the thread's draft as it is now. The task tells whether that is on the disk.</summary>
    Task<bool> Write(string id)
    {
        var draft = drafts.GetValueOrDefault(id);
        var text = draft is null || draft.Empty ? null : JsonSerializer.Serialize(draft);
        if (text is null) drafts.Remove(id);
        lock (gate)
        {
            var change = changes[id];
            change.Flying++;
            change.Since = null;
            var (version, life) = (change.Asked = change.Version, lives.GetValueOrDefault(id));
            return Then(id, () => Commit(id, text, version, life));
        }
    }

    Task<bool> Then(string id, Func<bool> next)
    {
        lock (gate)
            return writers[id] = (writers.GetValueOrDefault(id) ?? Task.FromResult(true)).ContinueWith(_ => next(), CancellationToken.None, TaskContinuationOptions.None, TaskScheduler.Default);
    }

    bool Commit(string id, string? text, long version, int life)
    {
        string? failed = null;
        bool aside;
        lock (gate)
        {
            if (lives.GetValueOrDefault(id) != life) return false;
            aside = unreadable.Contains(id);
        }
        try
        {
            if (aside)
            {
                SetAside(id);
                lock (gate) unreadable.Remove(id);
            }
            write(FileOf(id), text);
        }
        catch (Exception e)
        {
            failed = e.Message;
        }
        bool tell;
        lock (gate)
        {
            // Retired while it was written: the file goes next.
            if (lives.GetValueOrDefault(id) != life || !changes.TryGetValue(id, out var change)) return false;
            change.Flying--;
            if (failed is null)
            {
                if (change.Version == version) changes.Remove(id);
                else if (change.Since is { } since) change.First = since;
                tell = unsaved.Remove(id);
            }
            else
            {
                change.NotBefore = now() + Pause;
                tell = unsaved.Add(id);
            }
        }
        if (failed is not null) log($"the unsent message of {id} could not be written: {failed}");
        if (tell) post(() => Changed?.Invoke(id, null));
        return failed is null;
    }

    void SetAside(string id)
    {
        if (!File.Exists(FileOf(id))) return;
        var to = Path.Combine(folder, id + Aside);
        for (var n = 2; File.Exists(to); n++) to = Path.Combine(folder, $"{id}~{n}{Aside}");
        File.Move(FileOf(id), to);
    }

    /// <summary>Writes a draft whole and then moves it in its place; null deletes it.</summary>
    public static void WriteFile(string file, string? text)
    {
        if (text is null)
        {
            if (File.Exists(file)) File.Delete(file);
            return;
        }
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var temp = file + ".tmp";
        using (var stream = new FileStream(temp, FileMode.Create, FileAccess.Write, FileShare.None))
        {
            stream.Write(System.Text.Encoding.UTF8.GetBytes(text));
            stream.Flush(true);
        }
        File.Move(temp, file, overwrite: true);
    }

    /// <summary>The thread was deleted or archived: its draft goes, and no write of it comes later.</summary>
    public void Retire(string id)
    {
        var had = drafts.Remove(id);
        lock (gate)
        {
            lives[id] = lives.GetValueOrDefault(id) + 1;
            changes.Remove(id);
            unsaved.Remove(id);
            unreadable.Remove(id);
            Then(id, () =>
            {
                try
                {
                    write(FileOf(id), null);
                    if (Directory.Exists(folder))
                        foreach (var file in Directory.EnumerateFiles(folder, id + "*" + Aside).ToList()) File.Delete(file);
                    return true;
                }
                catch (Exception e)
                {
                    log($"the unsent message of {id} was not deleted: {e.Message}");
                    return false;
                }
            });
        }
        if (had) Changed?.Invoke(id, null);
    }

    /// <summary>Ends when what was asked for so far was tried.</summary>
    public Task Written()
    {
        lock (gate) return Task.WhenAll(writers.Values);
    }

    /// <summary>Writes everything and waits for it (a quit), at most <paramref name="most"/>. False when something is not on the disk.</summary>
    public bool Flush(TimeSpan most)
    {
        WriteDue(all: true);
        if (!Written().Wait(most)) return false;
        lock (gate) return changes.Count == 0;
    }
}
