using System.Text.Json.Serialization;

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
    /// <summary>The box as it was sent (<see cref="BoxState.Revision"/>): only that one is emptied. -1 when it came from elsewhere.</summary>
    public long Revision { get; set; } = -1;
    /// <summary>The recalled message, or the text put in the box, that it was.</summary>
    public string From { get; set; } = "";
}

/// <summary>A message you sent before, or a text put in the box, by what names it: two equal ones are two.</summary>
public readonly record struct SentMessage(string Key, string Text);

/// <summary>What the box holds: the text, the caret, the files added to it, and which edit it is.</summary>
public sealed class BoxState
{
    public string Text { get; set; } = "";
    public int Caret { get; set; }
    public List<string> Files { get; set; } = [];
    public long Revision { get; set; }
}

/// <summary>A walk through the messages sent before (Up and Down): where it is, what you were writing when it began, and what
/// you changed in the ones you passed.</summary>
public sealed class DraftWalk
{
    /// <summary>The messages walked, the newest last. After a restart it is filled again by the next step.</summary>
    [JsonIgnore] public List<SentMessage> List { get; set; } = [];
    /// <summary>0 is the newest; -1 what you were writing.</summary>
    public int At { get; set; } = -1;
    public string Key { get; set; } = "";
    public string Original { get; set; } = "";
    public BoxState Aside { get; set; } = new();
    public Dictionary<string, BoxState> Edits { get; set; } = [];
    /// <summary>The texts put in the box (a command from an answer, a message that was not sent): steps of the walk too.</summary>
    public List<SentMessage> Puts { get; set; } = [];
}

/// <summary>A record of the conversation that confirmed a message: it confirms no other.</summary>
public sealed record ClaimedRecord(string Key, string Conversation, DateTimeOffset At);

/// <summary>A thread's unsent message and what belongs to it.</summary>
public sealed class ChatDraft
{
    public string Text { get; set; } = "";
    public int Caret { get; set; }
    /// <summary>The files added by the button, a paste or a drop whose path is still in the text.</summary>
    public List<string> Files { get; set; } = [];
    /// <summary>Which edit the text is, and the last number given to one: a text typed anew is another edit than its equal.</summary>
    public long Revision { get; set; }
    public long Edits { get; set; }
    public DraftWalk? Walk { get; set; }
    public List<WaitingMessage> Waiting { get; set; } = [];
    public List<ClaimedRecord> Claimed { get; set; } = [];

    /// <summary>Whether the box holds something of yours that was not sent. A message only recalled is not.</summary>
    [JsonIgnore]
    public bool Unsent
    {
        get
        {
            var text = !string.IsNullOrWhiteSpace(Text);
            if (Walk is not { } walk) return text;
            return walk.Edits.Count > 0 || walk.Puts.Exists(p => p.Key != walk.Key)
                || (walk.At < 0 ? text : !string.IsNullOrWhiteSpace(walk.Aside.Text) || text && (Text != walk.Original || walk.Puts.Exists(p => p.Key == walk.Key)));
        }
    }

    [JsonIgnore]
    public bool Empty => Text.Length == 0 && Walk is null && Waiting.Count == 0 && Claimed.Count == 0;

    /// <summary>Whether a file gave every part of it: a missing one is null, whatever the types say.</summary>
    [JsonIgnore]
    public bool Whole
    {
        get
        {
            static bool Box(BoxState? box) => box is { Text: not null, Files: not null } && box.Files.TrueForAll(f => f is not null);
            static bool Sent(SentMessage m) => m is { Key: not null, Text: not null };
            return Text is not null && Files is not null && Files.TrueForAll(f => f is not null)
                && Waiting is not null && Waiting.TrueForAll(w => w is { Id: not null, Text: not null, Conversation: not null, From: not null } && Enum.IsDefined(w.State))
                && Claimed is not null && Claimed.TrueForAll(c => c is { Key: not null, Conversation: not null })
                && (Walk is null || Walk is { At: >= -1, Key: not null, Original: not null, Edits: not null, Puts: not null } && Box(Walk.Aside)
                    && Walk.Edits.Values.All(Box) && Walk.Puts.TrueForAll(Sent));
        }
    }

    // ---------- the box ----------

    public BoxState Box() => new() { Text = Text, Caret = Caret, Files = [.. Files], Revision = Revision };

    void Show(BoxState box) => (Text, Caret, Files, Revision) = (box.Text, Math.Clamp(box.Caret, 0, box.Text.Length), [.. box.Files], box.Revision);

    void ShowStep()
    {
        var walk = Walk!;
        (walk.Key, walk.Original) = walk.List[^(walk.At + 1)];
        Show(walk.Edits.GetValueOrDefault(walk.Key) ?? new BoxState { Text = walk.Original, Caret = walk.Original.Length, Revision = ++Edits });
    }

    /// <summary>Another text in the box.</summary>
    public void Write(string text, int caret)
    {
        (Text, Caret, Revision) = (text, caret, ++Edits);
        Files.RemoveAll(f => !text.Contains(f, StringComparison.OrdinalIgnoreCase));
    }

    // ---------- the walk ----------

    /// <summary>Where the walk is in its list, -1 when its message is not in it (a restart, with that part not loaded).</summary>
    static int Resume(DraftWalk walk, IEnumerable<SentMessage> sent)
    {
        if (walk.List.Count > 0) return walk.At;
        walk.List = [.. sent, .. walk.Puts];
        var at = walk.List.FindIndex(m => m.Key == walk.Key);
        return at < 0 ? -1 : walk.List.Count - 1 - at;
    }

    /// <summary>Remembers what the box holds before the walk goes on. True when its step is gone from the list: a text that was
    /// only offered, or one you emptied.</summary>
    bool Leave()
    {
        var walk = Walk!;
        if (walk.At < 0)
        {
            walk.Aside = Box();
            return false;
        }
        var blank = string.IsNullOrWhiteSpace(Text);
        if (blank || Text == walk.Original) walk.Edits.Remove(walk.Key);
        else walk.Edits[walk.Key] = Box();
        if (!blank && (Text != walk.Original || walk.Key.StartsWith(Kept, StringComparison.Ordinal))) return false;
        if (walk.Puts.RemoveAll(p => p.Key == walk.Key) == 0) return false;
        walk.List.RemoveAll(p => p.Key == walk.Key);
        return true;
    }

    /// <summary>The end of the walk: what you were writing is in the box again.</summary>
    void Back()
    {
        var walk = Walk!;
        Show(walk.Aside);
        (walk.At, walk.Key, walk.Original, walk.Aside, walk.List) = (-1, "", "", new BoxState(), []);
        if (walk.Edits.Count == 0 && walk.Puts.Count == 0) Walk = null;
    }

    /// <summary>Up: the message sent before. False when there is none.</summary>
    public bool Up(IReadOnlyList<SentMessage> sent)
    {
        var next = 0;
        if (Walk is { At: >= 0 } walk)
        {
            next = Resume(walk, sent) + 1;
            if (next >= walk.List.Count) return false;
            if (Leave()) next--;
        }
        else
        {
            if (sent.Count + (Walk?.Puts.Count ?? 0) == 0) return false;
            walk = Walk ??= new DraftWalk();
            walk.List = [.. sent, .. walk.Puts];
            Leave();
        }
        walk.At = next;
        ShowStep();
        return true;
    }

    /// <summary>Down: the next newer one, and after the newest what you were writing.</summary>
    public bool Down(IReadOnlyList<SentMessage> sent)
    {
        if (Walk is not { At: >= 0 } walk) return false;
        var next = Resume(walk, sent) - 1;
        Leave();
        if (next < 0) Back();
        else
        {
            walk.At = next;
            ShowStep();
        }
        return true;
    }

    const string Offered = "put:", Kept = "kept:";

    /// <summary>Puts a text in the box. What was there is set aside whole, and Down gives it back. A text that is yours
    /// (<paramref name="mine"/>) stays until you send or empty it; one only offered goes when you leave it unchanged.</summary>
    public void Put(string text, bool mine, IReadOnlyList<SentMessage> sent)
    {
        var walk = Walk ??= new DraftWalk();
        var newer = 0;
        if (walk.At >= 0)
        {
            newer = Resume(walk, sent) + 1;
            if (Leave()) newer--;
        }
        else
        {
            walk.List = [.. sent, .. walk.Puts];
            Leave();
        }
        var put = new SentMessage((mine ? Kept : Offered) + Guid.NewGuid().ToString("N"), text);
        walk.Puts.Add(put);
        walk.List.Insert(walk.List.Count - newer, put);
        walk.At = newer;
        ShowStep();
    }

    /// <summary>A message was sent: what it was in the box goes, wherever that is now, and nothing written since. After a text put
    /// in the box comes what it had set aside; after a recalled message what you were writing.</summary>
    public void Clear(WaitingMessage sent)
    {
        if (sent.Revision < 0) return;
        if (Revision == sent.Revision)
        {
            if (Walk is not { At: >= 0 } walk)
            {
                Show(new BoxState());
                return;
            }
            walk.Edits.Remove(walk.Key);
            var put = walk.Puts.RemoveAll(p => p.Key == walk.Key) > 0;
            walk.List.RemoveAll(p => p.Key == walk.Key && put);
            if (put && walk.At > 0 && walk.List.Count >= walk.At)
            {
                walk.At--;
                ShowStep();
            }
            else Back();
            return;
        }
        if (Walk is not { } on) return;
        if (on.Aside.Revision == sent.Revision) on.Aside = new BoxState();
        var edited = on.Edits.TryGetValue(sent.From, out var left);
        if (edited && left!.Revision == sent.Revision) on.Edits.Remove(sent.From);
        if (sent.From != on.Key && (!edited || left!.Revision == sent.Revision)) on.Puts.RemoveAll(p => p.Key == sent.From);
        if (on is { At: < 0, Edits.Count: 0, Puts.Count: 0 }) Walk = null;
    }
}
