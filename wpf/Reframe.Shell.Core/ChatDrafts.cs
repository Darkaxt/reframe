using System.Globalization;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What became of a message for a session: nothing was written (it may be sent again), it was written up to its Enter,
/// or the writing broke off on the way.</summary>
public enum SendOutcome { NotWritten, Written, Uncertain }

public enum WaitingState { Writing, Written, Queued, Uncertain, NotWritten }

/// <summary>A message that left the box and that the session's transcript has not shown yet.</summary>
public sealed class WaitingMessage
{
    public string Id { get; set; } = "";
    public string Text { get; set; } = "";
    /// <summary>The conversation it was sent to: only a record in that one confirms it.</summary>
    public string Conversation { get; set; } = "";
    public DateTimeOffset At { get; set; }
    public WaitingState State { get; set; }
    public string? Error { get; set; }
}

/// <summary>A walk through the messages sent before (Up and Down): where it is, what you were writing when it began, and what
/// you changed in the ones you passed.</summary>
public sealed class DraftWalk
{
    /// <summary>The sent messages as they were when the walk began, the newest last.</summary>
    [System.Text.Json.Serialization.JsonIgnore] public IReadOnlyList<string> Sent { get; set; } = [];
    /// <summary>0 is the newest sent message; -1 what you were writing.</summary>
    public int At { get; set; } = -1;
    public string Original { get; set; } = "";
    public string Aside { get; set; } = "";
    public Dictionary<string, string> Edits { get; set; } = [];
}

/// <summary>A thread's unsent message and what belongs to it.</summary>
public sealed class ChatDraft
{
    public string Text { get; set; } = "";
    public int Caret { get; set; }
    public DraftWalk? Walk { get; set; }
    /// <summary>The files added by the button, a paste or a drop whose path is still in the text.</summary>
    public List<string> Files { get; set; } = [];
    public List<WaitingMessage> Waiting { get; set; } = [];
    /// <summary>The transcript's records that confirmed a message already, while another one waits.</summary>
    public List<string> Claimed { get; set; } = [];

    /// <summary>Whether the box holds something of yours that was not sent. A message only recalled is not.</summary>
    [System.Text.Json.Serialization.JsonIgnore]
    public bool Unsent => Walk is { } walk
        ? walk.Aside.Trim().Length > 0 || walk.Edits.Count > 0 || Text.Trim().Length > 0 && (walk.At < 0 || Text != walk.Original)
        : Text.Trim().Length > 0;

    [System.Text.Json.Serialization.JsonIgnore]
    public bool Empty => Text.Length == 0 && Walk is null && Waiting.Count == 0;
}

/// <summary>The unsent messages of all threads: one per thread, whatever window shows it, each in a file of its own. Used from
/// the UI thread; one worker writes the files, in order. A draft that was retired or changed since is never written late.</summary>
public sealed partial class ChatDrafts
{
    static readonly TimeSpan Quiet = TimeSpan.FromMilliseconds(500), Longest = TimeSpan.FromSeconds(1), Patience = TimeSpan.FromMinutes(2);
    readonly string folder;
    readonly Func<DateTimeOffset> now;
    readonly Action<string, string?> write;
    readonly Action<string> log;
    readonly Dictionary<string, ChatDraft> drafts = new(StringComparer.Ordinal);
    // When each changed draft was first and last changed since its last write.
    readonly Dictionary<string, (DateTimeOffset First, DateTimeOffset Last)> dirty = new(StringComparer.Ordinal);
    // The newest write asked for of each thread: the worker drops an older one. Shared with the worker.
    readonly Dictionary<string, long> newest = new(StringComparer.Ordinal);
    long revision;
    Task writing = Task.CompletedTask;

    /// <summary>A thread's draft changed; the source is what changed it (a box does not need its own edits back).</summary>
    public event Action<string, object?>? Changed;

    /// <summary>Something waits to be written (<see cref="NextWrite"/>).</summary>
    public event Action? Touched;

    public IReadOnlyCollection<string> Ids => drafts.Keys;

    public ChatDrafts(string folder, Func<DateTimeOffset>? now = null, Action<string, string?>? write = null, Action<string>? log = null)
    {
        this.folder = folder;
        this.now = now ?? (() => DateTimeOffset.UtcNow);
        this.write = write ?? WriteFile;
        this.log = log ?? (_ => { });
    }

    string FileOf(string id) => Path.Combine(folder, id + ".json");

    /// <summary>Reads the kept drafts. Only after the threads were loaded: a file of a thread that is no more goes.</summary>
    public void Load(Func<string, bool> known)
    {
        if (!Directory.Exists(folder)) return;
        foreach (var file in Directory.EnumerateFiles(folder, "*.json").ToList())
        {
            var id = Path.GetFileNameWithoutExtension(file);
            try
            {
                if (!known(id))
                {
                    File.Delete(file);
                    continue;
                }
                if (JsonSerializer.Deserialize<ChatDraft>(File.ReadAllText(file)) is not { } draft) continue;
                // Reframe stopped while it was written: whether it went in is not known.
                foreach (var waiting in draft.Waiting.Where(w => w.State == WaitingState.Writing)) waiting.State = WaitingState.Uncertain;
                if (draft.Waiting.Any(w => w.State != WaitingState.NotWritten && Same(w.Text, draft.Text))) Clear(draft);
                drafts[id] = draft;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
            {
                log($"the unsent message of {id} could not be read: {e.Message}");
            }
        }
    }

    public ChatDraft Of(string id) => drafts.GetValueOrDefault(id) ?? new ChatDraft();

    /// <summary>Whether the thread holds something of yours: a message not sent, or one not known to have arrived.</summary>
    public bool Holds(string id) => drafts.TryGetValue(id, out var d) && (d.Unsent || d.Waiting.Count > 0);

    /// <summary>Whether it shows a mark: a message not sent, or a send that needs a look.</summary>
    public bool Marked(string id) => drafts.TryGetValue(id, out var d)
        && (d.Unsent || d.Waiting.Any(w => w.State is WaitingState.Uncertain or WaitingState.NotWritten));

    public bool AnyWaiting(string id) => drafts.TryGetValue(id, out var d) && d.Waiting.Any(w => w.State != WaitingState.NotWritten);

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
        draft = Mine(id);
        (draft.Text, draft.Caret) = (text, caret);
        draft.Files.RemoveAll(f => !text.Contains(f, StringComparison.OrdinalIgnoreCase));
        Told(id, source);
    }

    /// <summary>Files whose paths were just put in the text by a button, a paste or a drop.</summary>
    public void Added(string id, IEnumerable<string> files)
    {
        var draft = Mine(id);
        draft.Files.AddRange(files.Where(f => !draft.Files.Contains(f) && draft.Text.Contains(f, StringComparison.OrdinalIgnoreCase)));
        Touch(id);
    }

    /// <summary>Up: the message sent before. False when there is none.</summary>
    public bool Up(string id, IReadOnlyList<string> sent)
    {
        var draft = Of(id);
        var walk = draft.Walk;
        if (walk is null || walk.At < 0 || walk.Sent.Count == 0)
        {
            // A walk begins with the messages of now. One kept over a restart goes on from the message it was at.
            var at = walk is { At: >= 0 } ? sent.Reverse().ToList().IndexOf(walk.Original) : -1;
            if (sent.Count == 0) return false;
            draft = Mine(id);
            walk ??= draft.Walk = new DraftWalk();
            walk.Sent = [.. sent];
            if (walk.At < 0) walk.Aside = draft.Text;
            else Keep(draft, walk);
            walk.At = at;
        }
        else
        {
            if (walk.At >= walk.Sent.Count - 1) return false;
            Keep(draft, walk);
        }
        if (walk.At >= walk.Sent.Count - 1) return false;
        walk.At++;
        ShowSent(draft, walk);
        Told(id, null);
        return true;
    }

    /// <summary>Down: the next newer one, and after the newest what you were writing.</summary>
    public bool Down(string id)
    {
        var draft = Of(id);
        if (draft.Walk is not { At: >= 0 } walk) return false;
        Keep(draft, walk);
        walk.At = walk.Sent.Count == 0 ? -1 : walk.At - 1;
        if (walk.At >= 0) ShowSent(draft, walk);
        else
        {
            (draft.Text, draft.Caret) = (walk.Aside, walk.Aside.Length);
            (walk.Aside, walk.Original) = ("", "");
            if (walk.Edits.Count == 0) draft.Walk = null;
        }
        Told(id, null);
        return true;
    }

    static void Keep(ChatDraft draft, DraftWalk walk)
    {
        if (draft.Text != walk.Original) walk.Edits[walk.Original] = draft.Text;
        else walk.Edits.Remove(walk.Original);
    }

    static void ShowSent(ChatDraft draft, DraftWalk walk)
    {
        walk.Original = walk.Sent[walk.Sent.Count - 1 - walk.At];
        draft.Text = walk.Edits.GetValueOrDefault(walk.Original) ?? walk.Original;
        draft.Caret = draft.Text.Length;
    }

    /// <summary>Puts a text in the box. What you were writing is set aside whole: Down gives it back, and so does sending.</summary>
    public void Put(string id, string text, IReadOnlyList<string>? sent = null)
    {
        var draft = Mine(id);
        if (draft.Unsent)
        {
            var walk = draft.Walk ??= new DraftWalk();
            if (walk.At < 0) walk.Aside = walk.Aside.Length > 0 && draft.Text.Length > 0 ? walk.Aside + "\n\n" + draft.Text : draft.Text.Length > 0 ? draft.Text : walk.Aside;
            else Keep(draft, walk);
            (walk.Sent, walk.At, walk.Original) = ([.. sent ?? [], text], 0, text);
        }
        else draft.Walk = null;
        (draft.Text, draft.Caret) = (text, text.Length);
        Told(id, null);
    }

    // ---------- sending ----------

    /// <summary>A send begins. It is written down before the first character goes to the session.</summary>
    public string Begin(string id, string conversation, string text)
    {
        var draft = Mine(id);
        var waiting = new WaitingMessage { Id = Guid.NewGuid().ToString("N"), Text = text, Conversation = conversation, At = now(), State = WaitingState.Writing };
        draft.Waiting.RemoveAll(w => w.State == WaitingState.NotWritten && Same(w.Text, text));
        draft.Waiting.Add(waiting);
        dirty[id] = (now(), now());
        Write(id);
        Changed?.Invoke(id, null);
        return waiting.Id;
    }

    /// <summary>How the send went. The box is emptied only of the message that was sent.</summary>
    public void End(string id, string waitingId, SendOutcome outcome, string? error = null)
    {
        if (!drafts.TryGetValue(id, out var draft) || draft.Waiting.Find(w => w.Id == waitingId) is not { } waiting) return;
        if (waiting.State == WaitingState.Writing)
            waiting.State = outcome switch { SendOutcome.Written => WaitingState.Written, SendOutcome.Uncertain => WaitingState.Uncertain, _ => WaitingState.NotWritten };
        waiting.Error = error;
        if (outcome != SendOutcome.NotWritten && Same(draft.Text, waiting.Text)) Clear(draft);
        Told(id, null);
    }

    /// <summary>Empties the box of a sent message; what you were writing before you recalled it comes back.</summary>
    static void Clear(ChatDraft draft)
    {
        var back = "";
        if (draft.Walk is { } walk)
        {
            walk.Edits.Remove(walk.Original);
            back = walk.At >= 0 ? walk.Aside : "";
            (walk.At, walk.Aside, walk.Original) = (-1, "", "");
            if (walk.Edits.Count == 0) draft.Walk = null;
        }
        (draft.Text, draft.Caret) = (back, back.Length);
        draft.Files.RemoveAll(f => !back.Contains(f, StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>A user message in the transcript: what names its row, when it was recorded, and its text.</summary>
    public readonly record struct Record(string Key, DateTimeOffset At, string Text);

    /// <summary>Your messages in a transcript, as what confirms a send.</summary>
    public static List<Record> RecordsOf(IEnumerable<ChatItem> items) =>
        [.. items.OfType<UserMessageItem>().Where(u => u.Uuid is not null && DateTimeOffset.TryParse(u.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out _))
            .Select(u => new Record(u.Uuid!, DateTimeOffset.Parse(u.Timestamp!, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal), u.Text))];

    /// <summary>Confirms the waiting messages the conversation's records show, each record at most one: the oldest record with the
    /// text and a time not before the send is the oldest waiting message's. What the client has in its queue waits on.</summary>
    public bool Seen(string id, string conversation, IEnumerable<Record> records, IEnumerable<string>? queued = null)
    {
        if (!drafts.TryGetValue(id, out var draft)) return false;
        List<WaitingMessage> open = [.. draft.Waiting.Where(w => w.State != WaitingState.NotWritten && w.Conversation == conversation).OrderBy(w => w.At)];
        if (open.Count == 0) return false;
        var changed = false;
        foreach (var record in records.OrderBy(r => r.At))
        {
            if (open.Count == 0) break;
            if (draft.Claimed.Contains(record.Key)) continue;
            if (open.Find(w => NotBefore(record.At, w.At) && Same(w.Text, record.Text)) is not { } waiting) continue;
            open.Remove(waiting);
            draft.Waiting.Remove(waiting);
            draft.Claimed.Add(record.Key);
            // The record can be faster than the end of the send.
            if (waiting.State == WaitingState.Writing && Same(draft.Text, waiting.Text)) Clear(draft);
            changed = true;
        }
        List<string> held = [.. queued ?? []];
        foreach (var waiting in open)
        {
            var at = held.FindIndex(q => Same(q, waiting.Text));
            if (at >= 0) held.RemoveAt(at);
            if (at >= 0 == (waiting.State == WaitingState.Queued)) continue;
            waiting.State = at >= 0 ? WaitingState.Queued : WaitingState.Written;
            changed = true;
        }
        if (draft.Waiting.All(w => w.State == WaitingState.NotWritten)) draft.Claimed.Clear();
        if (changed) Told(id, null);
        return changed;
    }

    /// <summary>The thread's client named its conversation itself: messages on their way are looked for in that one.</summary>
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
        }
    }

    /// <summary>You settle a message yourself: it goes from the list, or back in the box.</summary>
    public void Settle(string id, string waitingId, bool putBack)
    {
        if (!drafts.TryGetValue(id, out var draft) || draft.Waiting.Find(w => w.Id == waitingId) is not { } waiting) return;
        draft.Waiting.Remove(waiting);
        if (putBack && !Same(draft.Text, waiting.Text)) Put(id, waiting.Text);
        else Told(id, null);
    }

    /// <summary>Gemini's client records whole seconds: those are compared as such.</summary>
    static bool NotBefore(DateTimeOffset record, DateTimeOffset sent) =>
        record >= sent || record.Ticks % TimeSpan.TicksPerSecond == 0 && record >= sent.AddTicks(-(sent.Ticks % TimeSpan.TicksPerSecond));

    [GeneratedRegex(@"""[^""\n]+\.(?:png|jpe?g|gif|webp)""|\S+\.(?:png|jpe?g|gif|webp)(?=\s|$)|\[Image(?: #\d+)?\]", RegexOptions.IgnoreCase)] private static partial Regex Pictured();
    [GeneratedRegex(@"^!\s*")] private static partial Regex Shell();

    /// <summary>The same message, as the client records it: a picture's path becomes a mark there, and line ends differ.</summary>
    public static bool Same(string a, string b) => a == b || Plain(a) == Plain(b);

    static string Plain(string text) =>
        string.Join(' ', Shell().Replace(Pictured().Replace(ClientCommand.Parse(text)?.Text ?? text.Trim(), " "), "! ").Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));

    // ---------- the files ----------

    void Told(string id, object? source)
    {
        Touch(id);
        Changed?.Invoke(id, source);
    }

    void Touch(string id)
    {
        var at = now();
        dirty[id] = dirty.TryGetValue(id, out var was) ? (was.First, at) : (at, at);
        Touched?.Invoke();
    }

    /// <summary>When the next write is due: half a second after the last key, a second after the first at the latest.</summary>
    public DateTimeOffset? NextWrite => dirty.Count == 0 ? null : dirty.Values.Min(Due);

    static DateTimeOffset Due((DateTimeOffset First, DateTimeOffset Last) d) => d.Last + Quiet < d.First + Longest ? d.Last + Quiet : d.First + Longest;

    /// <summary>Writes the drafts that are due, or all of them.</summary>
    public void WriteDue(bool all = false)
    {
        var at = now();
        foreach (var id in dirty.Where(d => all || Due(d.Value) <= at).Select(d => d.Key).ToList()) Write(id);
    }

    void Write(string id)
    {
        dirty.Remove(id);
        var draft = drafts.GetValueOrDefault(id);
        var text = draft is null || draft.Empty ? null : JsonSerializer.Serialize(draft);
        if (text is null) drafts.Remove(id);
        Ask(id, text);
    }

    void Ask(string id, string? text)
    {
        long mine;
        lock (newest) newest[id] = mine = ++revision;
        writing = writing.ContinueWith(_ =>
        {
            lock (newest)
                if (newest.GetValueOrDefault(id) != mine) return;
            try
            {
                write(FileOf(id), text);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                log($"the unsent message of {id} could not be written: {e.Message}");
            }
        }, TaskScheduler.Default);
    }

    /// <summary>Writes a draft whole and then moves it in its place; null deletes it.</summary>
    public static void WriteFile(string file, string? text)
    {
        if (text is null)
        {
            File.Delete(file);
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
        dirty.Remove(id);
        Ask(id, null);
        if (had) Changed?.Invoke(id, null);
    }

    /// <summary>Ends when what was asked for so far is on the disk.</summary>
    public Task Written => writing;

    /// <summary>Writes everything and waits for it (a quit), at most <paramref name="most"/>.</summary>
    public bool Flush(TimeSpan most)
    {
        WriteDue(all: true);
        return writing.Wait(most);
    }
}
