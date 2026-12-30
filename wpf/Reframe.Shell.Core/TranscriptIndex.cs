using System.Globalization;
using System.Text;

namespace Reframe.Shell.Core;

/// <summary>Where a turn starts in the transcript file: the byte offset of its user message's line, when it was sent and
/// the start of its text. <paramref name="Mine"/> is false for messages Reframe typed in (scheduled runs, other threads'
/// messages), interruptions and the CLI's own command output.</summary>
public sealed record TurnMark(long Offset, DateTimeOffset? At, string Text, bool Mine);

/// <summary>The Chat view's index of a transcript's turns, for its timeline and for loading whole turns around a place
/// in a long conversation. It streams the file once (a line is parsed only when it may be a user message) and then
/// only what was added; it keeps the marks, never the transcript. A file that got shorter (rewritten) is indexed
/// again from its start. One <see cref="Extend"/> at a time; the queries may run meanwhile.</summary>
public sealed class TranscriptIndex
{
    const int SnippetLength = 160;
    readonly List<TurnMark> marks = [];
    readonly object gate = new();
    readonly TranscriptModel scratch = new();
    long scanned;

    /// <summary>How far the file has been indexed (the offset after the last complete line read).</summary>
    public long Scanned { get { lock (gate) return scanned; } }

    public IReadOnlyList<TurnMark> Marks { get { lock (gate) return marks.ToArray(); } }

    /// <summary>Indexes what the file gained since the last call; true when marks were added or dropped.</summary>
    public bool Extend(string path)
    {
        long from;
        lock (gate) from = scanned;
        var reset = false;
        try
        {
            if (TranscriptHistory.Length(path) < from)
            {
                from = 0;
                reset = true;
            }
        }
        catch (IOException) { return false; }
        var added = new List<TurnMark>();
        var end = TranscriptReader.Scan(path, from, long.MaxValue, (offset, line) =>
        {
            if (Mark(offset, line) is { } mark) added.Add(mark);
        });
        lock (gate)
        {
            if (reset) marks.Clear();
            marks.AddRange(added);
            scanned = end;
        }
        return reset || added.Count > 0;
    }

    /// <summary>The start of the last turn at or before <paramref name="offset"/>, or null when none is known.</summary>
    public long? TurnAtOrBefore(long offset)
    {
        lock (gate)
        {
            var at = Find(offset + 1) - 1;
            return at >= 0 ? marks[at].Offset : null;
        }
    }

    /// <summary>The start of the first turn at or after <paramref name="offset"/>, or null when none is known.</summary>
    public long? TurnAtOrAfter(long offset)
    {
        lock (gate)
        {
            var at = Find(offset);
            return at < marks.Count ? marks[at].Offset : null;
        }
    }

    // The first mark at or after offset (marks are in file order).
    int Find(long offset)
    {
        int low = 0, high = marks.Count;
        while (low < high)
        {
            var mid = (low + high) / 2;
            if (marks[mid].Offset < offset) low = mid + 1;
            else high = mid;
        }
        return low;
    }

    TurnMark? Mark(long offset, ReadOnlySpan<byte> line)
    {
        // Claude's user lines and agy's user steps; everything else (most of the file) is skipped unparsed.
        if (line.IndexOf("\"type\":\"user\""u8) < 0 && line.IndexOf("\"USER_INPUT\""u8) < 0
            && line.IndexOf("\"queued_command\""u8) < 0) return null;
        scratch.Reset();
        scratch.Append([Encoding.UTF8.GetString(line)]);
        if (scratch.Items.OfType<UserMessageItem>().FirstOrDefault() is not { } user) return null;
        // The Chat view does not show these as turns either.
        if (user.MidTurn && InjectedMessage.Parse(user.Text) is { Body: "" }) return null;
        if (user.Text.StartsWith("[Image: source:", StringComparison.Ordinal)) return null;
        DateTimeOffset? at = DateTimeOffset.TryParse(user.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var when) ? when : null;
        return new TurnMark(offset, at, Snippet(user), IsMine(user));
    }

    /// <summary>Whether a user message is one you wrote (not typed in by Reframe, an interruption or the CLI's output),
    /// using its text-only blocks rather than rejecting literal "[image]" (#945).</summary>
    public static bool IsMine(UserMessageItem user) =>
        user.UserText.Length > 0 && IsMineText(user.UserText);

    /// <summary>Whether a user message is one you wrote (not typed in by Reframe, an interruption or the CLI's output).</summary>
    public static bool IsMine(string text) => text != "[image]" && IsMineText(text);

    static bool IsMineText(string text) =>
        InjectedMessage.Parse(text) is null
        && !text.StartsWith("[Request interrupted", StringComparison.Ordinal)
        && !text.StartsWith("<local-command", StringComparison.Ordinal)
        && !text.StartsWith("Caveat:", StringComparison.Ordinal)
        && !text.StartsWith("<system-reminder>", StringComparison.Ordinal);

    /// <summary>The start of a user message on one line, keeping literal "[image]" text intact (#945).</summary>
    public static string Snippet(UserMessageItem user) => SnippetCore(user.UserText, stripPlaceholder: false);

    /// <summary>The start of a message on one line: a slash command by its name, images and blank lines left out.</summary>
    public static string Snippet(string text) => SnippetCore(text, stripPlaceholder: true);

    static string SnippetCore(string text, bool stripPlaceholder)
    {
        text = PastedText.Plain(text);
        var command = text.IndexOf("<command-name>", StringComparison.Ordinal);
        var close = text.IndexOf("</command-name>", StringComparison.Ordinal);
        if (command >= 0 && close > command) text = text[(command + "<command-name>".Length)..close];
        var parts = text.Split(['\n', '\r', '\t', ' '], StringSplitOptions.RemoveEmptyEntries);
        var words = string.Join(' ', stripPlaceholder ? parts.Where(w => w != "[image]") : parts);
        return words.Length > SnippetLength ? words[..(SnippetLength - 1)] + "…" : words;
    }
}
