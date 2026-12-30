namespace Reframe.Shell.Core;

/// <summary>The record of a text that Reframe typed in, from its paste on (<see cref="PromptTyper.Sent"/>), and the rules that go by it.
/// <para>It arrived when the client's submit event tells this text (<see cref="SentText.IsIn"/>), or when the conversation holds it from its first Enter
/// on (<see cref="ArrivedIn"/>), and by nothing else (#929): an empty prompt, a redraw or a text that is gone tells nothing. Until then it is neither
/// delivered nor typed again, unless it is seen standing in the prompt still; after ten minutes whoever sent it is told that it is not known.</para>
/// <para>It is taken out of the prompt only by this record and when all of it stands there; a shorter beginning is only the rest of a removal
/// that Reframe has begun (<see cref="Holds"/>, #927).</para>
/// <para>Without an Enter nothing arrives: such a text is a message that waits, whatever its prompt shows and however long ago it was (#1024). Its
/// record then only tells what may be taken out before the next text.</para>
/// <para>Its time and its process are those of its first Enter, however long the wait after it (#997).</para></summary>
/// <param name="Text">All that was typed in: one or more messages together.</param>
/// <param name="Since">When it got its first Enter; before that, when it was pasted.</param>
/// <param name="Client">The process that got it: the screen of a later one says nothing about it.</param>
/// <param name="Entered">False when it was pasted and got no Enter yet.</param>
/// <param name="Own">That what stands there is what Reframe wrote, into a prompt seen empty: only then it may be taken out again. A text that looks
/// like it can be the user's (#927).</param>
/// <param name="Begun">Reframe has begun to take it out: it can be interrupted, and goes on later.</param>
public sealed record UnsureDelivery(SentText Text, DateTimeOffset Since, int Client = 0, bool Entered = true, bool Own = true, bool Begun = false)
{
    /// <summary>NotSent: it stands in the prompt still. NotEntered: it never got an Enter, and waits for its turn again.</summary>
    public enum Verdict { Wait, Arrived, NotSent, Unknown, NotEntered }

    /// <summary>How long it is looked for, whatever stands in the way. After that whoever sent it is told that it is not known, and what still stands in
    /// the prompt is the user's.</summary>
    public static readonly TimeSpan GivesUp = TimeSpan.FromMinutes(10);

    /// <summary>What the client takes the time of a message from can be a little earlier.</summary>
    static readonly TimeSpan Clocks = TimeSpan.FromSeconds(2);

    /// <summary>Whether the record still holds: the same process, and no key of the user's in it since.</summary>
    public bool StillOwn(int client, DateTimeOffset? lastUserKey) => Own && Client != 0 && client == Client && !(lastUserKey > Since);

    /// <summary>It after a look at a client that showed all of it before: a prompt without it ends the ownership for good, whatever stands there later
    /// (#927). A menu, a screen that cannot be read, and a cropped prompt that shows no text or hides the images, tell nothing.</summary>
    public UnsureDelivery Seen(ClientScreen.Look look) =>
        Own && (look.At == Standing.Prompt || look.At == Standing.Cropped && look.Text.Length > 0 && Text.Images == 0) && !Holds(look) ? this with { Own = false } : this;

    /// <summary>It after a later look: the record ends also with a key of the user's, and with another process.</summary>
    public UnsureDelivery After(ClientScreen.Look? look, int client, DateTimeOffset? lastUserKey) =>
        !StillOwn(client, lastUserKey) ? this with { Own = false } : look is { } there ? Seen(there) : this;

    /// <summary>Whether the prompt holds it: all of it, or what a removal that was begun has left.</summary>
    public bool Holds(ClientScreen.Look look) => Text.StandsIn(look) || Begun && Text.RestIn(look);

    /// <summary>Whether what stands in the prompt now may be taken out for it.</summary>
    public bool MayTakeOut(ClientScreen.Look look) => Own && Holds(look);

    /// <summary>Whether the conversation, or its client's queue, holds it from its first Enter on.</summary>
    public bool ArrivedIn(IEnumerable<(string Text, DateTimeOffset At)> said) => said.Any(s => s.At >= Since - Clocks && Text.IsIn(s.Text));

    /// <param name="look">Its thread's screen now; null when it cannot be read or that client does not run any more.</param>
    /// <param name="said">What the conversation holds of its user's messages, and what its client has in its queue.</param>
    public Verdict On(ClientScreen.Look? look, IEnumerable<(string Text, DateTimeOffset At)> said, DateTimeOffset now)
    {
        // Also without an Enter of Reframe's: the user can have sent what stood there.
        if (ArrivedIn(said)) return Verdict.Arrived;
        if (!Entered) return Verdict.NotEntered;
        if (now - Since >= GivesUp) return Verdict.Unknown;
        return look is { } there && MayTakeOut(there) ? Verdict.NotSent : Verdict.Wait;
    }

    /// <summary>The user's messages of a conversation and its client's queue, with their times, also those Reframe typed in.</summary>
    public static List<(string Text, DateTimeOffset At)> SaidIn(TranscriptModel model) =>
        [.. model.Items.OfType<UserMessageItem>().Select(u => (u.Text, u.Timestamp)).Concat(model.Queued.Select(q => (q.Text, q.Timestamp)))
            .Select(s => (s.Text, At: ChatDrafts.Time(s.Timestamp))).Where(s => s.At is not null).Select(s => (s.Text, s.At!.Value))];

    /// <summary>For whoever sent it, once it is given up.</summary>
    public static string NotKnown(string threadName) =>
        $"[Reframe: it is not known whether your message to \"{threadName}\" arrived: it was typed in, but the thread did not show that it was taken. Look with read_thread before you send it again.]";
}
