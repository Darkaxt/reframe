using System.Globalization;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Whether a message arrived: the conversation's own record of it says so.</summary>
public sealed partial class ChatDrafts
{
    /// <summary>A user message in the transcript: what names its row, when it was recorded, its text, and how many pictures it holds.</summary>
    public readonly record struct Record(string Key, DateTimeOffset At, string Text, int Pictures = 0);

    /// <summary>Your messages in a transcript, as what confirms a send: not what a command printed, an interruption's mark, or what
    /// Reframe or another thread put there.</summary>
    public static List<Record> RecordsOf(IEnumerable<ChatItem> items)
    {
        var records = new List<Record>();
        foreach (var said in Yours(items))
            if (said.Uuid is { } key && Time(said.Timestamp) is { } at)
                records.Add(new Record(key, at, said.Images.Count == 0 ? said.Text : string.Join('\n', said.Text.Split('\n').Where(l => l != "[image]")), said.Images.Count));
        return records;
    }

    internal static DateTimeOffset? Time(string? timestamp) =>
        DateTimeOffset.TryParse(timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var at) ? at : null;

    /// <summary>The messages of a conversation that you wrote.</summary>
    public static IEnumerable<UserMessageItem> Yours(IEnumerable<ChatItem> items) =>
        items.OfType<UserMessageItem>().Where(u => TranscriptIndex.IsMine(u.Text) && ClientCommand.Parse(u.Text) is null or { Kind: ClientCommand.What.Typed });

    /// <summary>Confirms the waiting messages the conversation's records show, each record at most one: the oldest record with the
    /// text and a time not before the send is the oldest waiting message's. What the client has in its queue since the send waits on.</summary>
    public bool Seen(string id, string conversation, IEnumerable<Record> records, IEnumerable<QueuedMessage>? queued = null)
    {
        if (!drafts.TryGetValue(id, out var draft)) return false;
        List<WaitingMessage> open = [.. draft.Waiting.Where(w => w.State != WaitingState.NotWritten && (w.State != WaitingState.Writing || w.Dispatched)
            && w.Conversation == conversation).OrderBy(w => w.At)];
        if (open.Count == 0) return false;
        var changed = false;
        foreach (var record in records.OrderBy(r => r.At))
        {
            if (open.Count == 0) break;
            if (draft.Claimed.Exists(c => c.Key == record.Key && c.Conversation == conversation)) continue;
            if (open.Find(w => NotBefore(record.At, w.At) && Same(w, record.Text, record.Pictures)) is not { } waiting) continue;
            open.Remove(waiting);
            draft.Waiting.Remove(waiting);
            draft.Claimed.Add(new ClaimedRecord(record.Key, conversation, record.At));
            // The record can be faster than the end of the send.
            if (waiting.State == WaitingState.Writing) draft.Clear(waiting);
            changed = true;
        }
        List<(string Text, DateTimeOffset At)> held = [];
        foreach (var q in queued ?? [])
            if (Time(q.Timestamp) is { } since) held.Add((q.Text, since));
        // While one is still written, its Enter is not in: an equal one in the queue is an older one.
        foreach (var waiting in open.Where(w => w.State != WaitingState.Writing))
        {
            var at = held.FindIndex(q => NotBefore(q.At, waiting.At) && Same(waiting, q.Text));
            if (at >= 0) held.RemoveAt(at);
            // Not there any more, and no record yet: it is on its way, or was taken out of the queue.
            if (at >= 0 == (waiting.State == WaitingState.Queued) || at < 0 && waiting.State != WaitingState.Queued) continue;
            waiting.State = at >= 0 ? WaitingState.Queued : WaitingState.Written;
            changed = true;
        }
        if (changed) Told(id, null);
        return changed;
    }

    /// <summary>The records that no message can take any more are forgotten: a message sent from now on is later than they are.</summary>
    void Forget(string id, ChatDraft draft)
    {
        var gone = draft.Claimed.RemoveAll(c => now() - c.At > TimeSpan.FromSeconds(2)
            && !draft.Waiting.Exists(w => w.Conversation == c.Conversation && w.State != WaitingState.NotWritten && NotBefore(c.At, w.At)));
        if (gone > 0) Touch(id);
    }

    /// <summary>Gemini's client records whole seconds: those are compared as such.</summary>
    static bool NotBefore(DateTimeOffset record, DateTimeOffset sent) =>
        record >= sent || record.Ticks % TimeSpan.TicksPerSecond == 0 && record >= sent.AddTicks(-(sent.Ticks % TimeSpan.TicksPerSecond));

    [GeneratedRegex(@"""[^""\n]+\.(?:png|jpe?g|gif|webp)""|\S+\.(?:png|jpe?g|gif|webp)(?=\s|$)", RegexOptions.IgnoreCase)] private static partial Regex PicturePath();
    [GeneratedRegex(@"\G\[Image(?: #\d+)?\]", RegexOptions.IgnoreCase)] private static partial Regex PictureMark();
    [GeneratedRegex(@"^(?:(!)\s*|(/\S+)\s+)")] private static partial Regex Command();

    /// <summary>The message as it is sent: without the ends' blanks, and without a terminal's escape character, which would end the
    /// paste it goes in as.</summary>
    public static string Sendable(string text) => text.Replace("\u001b", "").Trim();

    /// <summary><see cref="Same(string, string, int)"/> for a message with its images: they went in before the text, so the record
    /// begins with a mark for each.</summary>
    public static bool Same(WaitingMessage sent, string recorded, int pictures = 0) =>
        sent.Images.Count == 0 || sent.Typed is not null ? Same(sent.Typed ?? sent.Text, recorded, pictures)
        : ImageMarks.After(recorded, sent.Images.Count) is { } words && Same(sent.Text, words, pictures - sent.Images.Count);

    /// <summary>Whether a record is the message that was sent. Only what the client is known to change may differ: line ends, tabs
    /// (it makes four blanks of one), the blanks around a command, and a picture's path, which can be a mark there.</summary>
    public static bool Same(string sent, string recorded, int pictures = 0)
    {
        var (a, b) = (Plain(sent), Plain(recorded));
        if (a == b) return true;
        if (pictures <= 0 && !b.Contains("[Image", StringComparison.OrdinalIgnoreCase)) return false;
        var paths = PicturePath().Matches(a);
        if (paths.Count == 0) return false;
        var (from, at) = (0, 0);
        void Blanks()
        {
            while (at < b.Length && char.IsWhiteSpace(b[at])) at++;
        }
        bool Words(int to)
        {
            var words = a.AsSpan(from, to - from).Trim();
            Blanks();
            if (!b.AsSpan(at).StartsWith(words, StringComparison.Ordinal)) return false;
            at += words.Length;
            Blanks();
            return true;
        }
        foreach (Match path in paths)
        {
            if (!Words(path.Index)) return false;
            if (b.AsSpan(at).StartsWith(path.Value, StringComparison.Ordinal)) at += path.Length;
            else if (PictureMark().Match(b, at) is { Success: true } mark) at += mark.Length;
            else if (pictures-- <= 0) return false;
            from = path.Index + path.Length;
        }
        return Words(a.Length) && at == b.Length;
    }

    static string Plain(string text) =>
        Command().Replace((ClientCommand.Parse(text)?.Text ?? PastedText.Plain(text)).Replace("\u001b", "").Replace("\r\n", "\n").Replace('\r', '\n').Replace("\t", "    ").Trim(), "$1$2 ");
}
