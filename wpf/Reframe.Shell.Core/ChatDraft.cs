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
    /// <summary>The files of its images, in their order; they go before the text.</summary>
    public List<string> Images { get; set; } = [];
    /// <summary>The text as it was typed in, where that is another: the client takes no images, so their paths went with it.</summary>
    public string? Typed { get; set; }
    /// <summary>The conversation it was sent to: only a record in that one confirms it.</summary>
    public string Conversation { get; set; } = "";
    /// <summary>When it went to the session, and before that when its send began: only what is not older can be it.</summary>
    public DateTimeOffset At { get; set; }
    public WaitingState State { get; set; }
    public string? Error { get; set; }
    /// <summary>The box as it was sent (<see cref="BoxState.Revision"/>): only that one is emptied. -1 when it came from elsewhere.</summary>
    public long Revision { get; set; } = -1;
    /// <summary>The recalled message, or the text put in the box, that it was.</summary>
    public string From { get; set; } = "";
    /// <summary>It goes to the session now: before that nothing the conversation or the client's queue shows can be it.</summary>
    public bool Dispatched { get; set; }
}

/// <summary>A message you sent before, or a text put in the box, by what names it: two equal ones are two.</summary>
public readonly record struct SentMessage(string Key, string Text)
{
    /// <summary>The files of its images, in their order; null for none.</summary>
    public IReadOnlyList<string>? Images { get; init; }
    /// <summary>Gives the files of the images that the transcript holds, once the message is recalled.</summary>
    [JsonIgnore] public Func<IReadOnlyList<string>>? Load { get; init; }

    /// <summary>The same with its files, as it can be kept.</summary>
    public SentMessage Whole() => Load is { } load ? new SentMessage(Key, Text) { Images = load() } : this;
}

/// <summary>What the box holds: the text, the caret, the files added to it, its images, and which edit it is.</summary>
public sealed class BoxState
{
    public string Text { get; set; } = "";
    public int Caret { get; set; }
    public List<string> Files { get; set; } = [];
    public List<string> Images { get; set; } = [];
    public long Revision { get; set; }

    [JsonIgnore] public bool Blank => Images.Count == 0 && string.IsNullOrWhiteSpace(Text);
}

/// <summary>A walk through the messages sent before (Up and Down): where it is, what you were writing when it began, and what
/// you changed in the ones you passed.</summary>
public sealed class DraftWalk
{
    /// <summary>The messages walked, the newest last. After a restart it is filled again by the next step.</summary>
    [JsonIgnore] public List<SentMessage> List { get; set; } = [];
    /// <summary>The conversation its messages were sent in; "" when that is not known.</summary>
    public string Conversation { get; set; } = "";
    /// <summary>0 is the newest; -1 what you were writing.</summary>
    public int At { get; set; } = -1;
    public string Key { get; set; } = "";
    public string Original { get; set; } = "";
    public List<string> OriginalImages { get; set; } = [];
    public BoxState Aside { get; set; } = new();
    public Dictionary<string, BoxState> Edits { get; set; } = [];
    /// <summary>The texts put in the box (a command from an answer, a message that was not sent): steps of the walk too.</summary>
    public List<SentMessage> Puts { get; set; } = [];
    /// <summary>For a put its key names, the step it was put over: the one Down, or its sending, gives back. None for what you
    /// were writing. Kept, so a restart walks the same way.</summary>
    public Dictionary<string, SentMessage> Over { get; set; } = [];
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
    /// <summary>The files of the images of the message, in their order. Their paths are not in the text.</summary>
    public List<string> Images { get; set; } = [];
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
            var text = !Blank;
            if (Walk is not { } walk) return text;
            return walk.Edits.Count > 0 || walk.Puts.Exists(p => p.Key != walk.Key)
                || (walk.At < 0 ? text : !walk.Aside.Blank || text && (!AsRecalled || walk.Puts.Exists(p => p.Key == walk.Key)));
        }
    }

    [JsonIgnore] bool Blank => Images.Count == 0 && string.IsNullOrWhiteSpace(Text);
    /// <summary>The recalled message is in the box as it was sent.</summary>
    [JsonIgnore] bool AsRecalled => Walk is { } walk && Text == walk.Original && Images.SequenceEqual(walk.OriginalImages);

    [JsonIgnore]
    public bool Empty => Text.Length == 0 && Images.Count == 0 && Walk is null && Waiting.Count == 0 && Claimed.Count == 0;

    /// <summary>Whether a file gave every part of it: a missing one is null, whatever the types say.</summary>
    [JsonIgnore]
    public bool Whole
    {
        get
        {
            static bool Paths(IReadOnlyList<string>? files) => files is not null && files.All(f => f is not null);
            static bool Box(BoxState? box) => box is { Text: not null } && Paths(box.Files) && Paths(box.Images);
            static bool Sent(SentMessage m) => m is { Key: not null, Text: not null } && (m.Images is null || Paths(m.Images));
            return Text is not null && Paths(Files) && Paths(Images)
                && Waiting is not null && Waiting.TrueForAll(w => w is { Id: not null, Text: not null, Conversation: not null, From: not null } && Paths(w.Images) && Enum.IsDefined(w.State))
                && Claimed is not null && Claimed.TrueForAll(c => c is { Key: not null, Conversation: not null })
                && (Walk is null || Walk is { At: >= -1, Key: not null, Original: not null, Edits: not null, Puts: not null, Over: not null, Conversation: not null } && Paths(Walk.OriginalImages) && Box(Walk.Aside)
                    && Walk.Edits.Values.All(Box) && Walk.Puts.TrueForAll(Sent) && Walk.Over.Values.All(Sent));
        }
    }

    // ---------- the box ----------

    public BoxState Box() => new() { Text = Text, Caret = Caret, Files = [.. Files], Images = [.. Images], Revision = Revision };

    void Show(BoxState box) => (Text, Caret, Files, Images, Revision) = (box.Text, Math.Clamp(box.Caret, 0, box.Text.Length), [.. box.Files], [.. box.Images], box.Revision);

    void ShowStep()
    {
        var walk = Walk!;
        Show(walk, walk.List[^(walk.At + 1)]);
    }

    void Show(DraftWalk walk, SentMessage step)
    {
        (walk.Key, walk.Original) = step;
        walk.OriginalImages = [.. step.Whole().Images ?? []];
        Show(walk.Edits.GetValueOrDefault(walk.Key) ?? new BoxState { Text = walk.Original, Caret = walk.Original.Length, Images = walk.OriginalImages, Revision = ++Edits });
    }

    /// <summary>Another text in the box.</summary>
    public void Write(string text, int caret)
    {
        (Text, Caret, Revision) = (text, caret, ++Edits);
        Files.RemoveAll(f => !text.Contains(f, StringComparison.OrdinalIgnoreCase));
    }

    /// <summary>Other images in the box.</summary>
    public void Show(IEnumerable<string> images) => (Images, Revision) = ([.. images], ++Edits);

    // ---------- the walk ----------

    /// <summary>The steps of the walk: the messages sent, each text put in the box before the step it was put over, the others last.</summary>
    static List<SentMessage> Listed(DraftWalk walk, IEnumerable<SentMessage> sent)
    {
        List<SentMessage> list = [.. sent];
        // In the order they were put: one put over another finds that one.
        foreach (var put in walk.Puts)
        {
            if (!walk.Over.TryGetValue(put.Key, out var over)) list.Add(put);
            else if (list.FindIndex(m => m.Key == over.Key) is >= 0 and var at) list.Insert(at, put);
            // A message from a part that is not loaded: it is older than all of these.
            else list.InsertRange(0, [put, over]);
        }
        return list;
    }

    /// <summary>Where the walk is in its list, which is made again after a restart.</summary>
    static int Resume(DraftWalk walk, IEnumerable<SentMessage> sent)
    {
        if (walk.List.Count > 0) return walk.At;
        walk.List = Listed(walk, sent);
        var at = walk.List.FindIndex(m => m.Key == walk.Key);
        if (at < 0) walk.List.Insert(at = 0, new SentMessage(walk.Key, walk.Original) { Images = walk.OriginalImages });
        return walk.At = walk.List.Count - 1 - at;
    }

    /// <summary>A text put in the box goes. What was put over it is over what it was put over itself. False when it is none.</summary>
    static bool RemovePut(DraftWalk walk, string key)
    {
        if (walk.Puts.RemoveAll(p => p.Key == key) == 0) return false;
        var at = walk.List.FindIndex(m => m.Key == key);
        // A newer step than the one shown is gone.
        if (walk.At > 0 && at > walk.List.Count - 1 - walk.At) walk.At--;
        if (at >= 0) walk.List.RemoveAt(at);
        var had = walk.Over.Remove(key, out var below);
        foreach (var put in walk.Over.Where(o => o.Value.Key == key).Select(o => o.Key).ToList())
            if (had) walk.Over[put] = below;
            else walk.Over.Remove(put);
        return true;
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
        var blank = Blank;
        if (blank || AsRecalled) walk.Edits.Remove(walk.Key);
        else walk.Edits[walk.Key] = Box();
        if (!blank && (!AsRecalled || walk.Key.StartsWith(Kept, StringComparison.Ordinal))) return false;
        return RemovePut(walk, walk.Key);
    }

    /// <summary>The end of the walk: what you were writing is in the box again.</summary>
    void Back()
    {
        var walk = Walk!;
        Show(walk.Aside);
        (walk.At, walk.Key, walk.Original, walk.OriginalImages, walk.Aside, walk.List) = (-1, "", "", [], new BoxState(), []);
        // What is left of them comes first in the next walk.
        walk.Over.Clear();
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
            walk.List = Listed(walk, sent);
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
    public void Put(string text, bool mine, IReadOnlyList<SentMessage> sent, IReadOnlyList<string>? images = null)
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
            walk.List = Listed(walk, sent);
            Leave();
        }
        var put = new SentMessage((mine ? Kept : Offered) + Guid.NewGuid().ToString("N"), text) { Images = images };
        walk.Puts.Add(put);
        if (newer > 0) walk.Over[put.Key] = walk.List[^newer].Whole();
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
            var under = walk.Over.TryGetValue(walk.Key, out var over);
            RemovePut(walk, walk.Key);
            if (!under)
            {
                Back();
                return;
            }
            // After a restart the list is not there yet: the next step makes it.
            walk.At = Math.Max(0, walk.List.Count - 1 - walk.List.FindIndex(m => m.Key == over.Key));
            Show(walk, over);
            return;
        }
        if (Walk is not { } on) return;
        if (on.Aside.Revision == sent.Revision) on.Aside = new BoxState();
        var edited = on.Edits.TryGetValue(sent.From, out var left);
        if (edited && left!.Revision == sent.Revision) on.Edits.Remove(sent.From);
        if (sent.From != on.Key && (!edited || left!.Revision == sent.Revision)) RemovePut(on, sent.From);
        if (on is { At: < 0, Edits.Count: 0, Puts.Count: 0 }) Walk = null;
    }

    /// <summary>The thread went on in another conversation: the messages recalled are not of that one. One you changed stays as a text
    /// of yours, one you did not gives way to what you were writing. True when anything of it changed.</summary>
    public bool Rebase(string conversation)
    {
        if (Walk is not { } walk || walk.Conversation == conversation) return false;
        var known = walk.Conversation.Length > 0;
        walk.Conversation = conversation;
        if (!known) return false;
        bool IsPut(string key) => walk.Puts.Exists(p => p.Key == key);
        var recalled = walk.At >= 0 && !IsPut(walk.Key);
        if (recalled)
        {
            if (Blank || AsRecalled) walk.Edits.Remove(walk.Key);
            else walk.Edits[walk.Key] = Box();
        }
        var kept = new Dictionary<string, SentMessage>();
        foreach (var (key, box) in walk.Edits.Where(e => !IsPut(e.Key)).ToList())
        {
            kept[key] = new SentMessage(Kept + Guid.NewGuid().ToString("N"), box.Text) { Images = box.Images };
            walk.Edits.Remove(key);
            walk.Edits[kept[key].Key] = box;
        }
        // First, as others can be put over them.
        walk.Puts.InsertRange(0, kept.Values);
        foreach (var (put, over) in walk.Over.ToList())
            if (kept.TryGetValue(over.Key, out var now)) walk.Over[put] = now;
            else if (!IsPut(over.Key)) walk.Over.Remove(put);
        foreach (var waiting in Waiting)
            if (kept.TryGetValue(waiting.From, out var now)) waiting.From = now.Key;
        walk.List = [];
        if (recalled && kept.TryGetValue(walk.Key, out var mine)) (walk.Key, walk.Original, walk.OriginalImages) = (mine.Key, mine.Text, [.. mine.Images ?? []]);
        else if (recalled) Back();
        return true;
    }
}
