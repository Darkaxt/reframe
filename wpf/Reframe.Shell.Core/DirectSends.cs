namespace Reframe.Shell.Core;

/// <summary>A text that is typed in and waits nowhere else (a note of Reframe's, a broadcast, a first brief): what is kept of it while it is on its way.</summary>
/// <param name="message">It as a message of its thread's queue.</param>
/// <param name="kept">Told when it becomes such a message: it is kept nowhere else any more.</param>
public sealed class DirectSend(HeldMessage message, Action? kept = null)
{
    public HeldMessage Message { get; } = message;
    public Action? Kept { get; } = kept;
    /// <summary>Its record from its paste on; null: nothing was written.</summary>
    public UnsureDelivery? Record { get; set; }
}

/// <summary>The one owner of each direct send that needs a proof, from before anything is written until its end (#1018). It leaves here once: with its
/// outcome (<see cref="End"/>), and whoever typed it queues it then if it has to wait or to be looked for; or with a stop of Reframe
/// (<see cref="Stop"/>), and then its end adds nothing. Tasks and messages of the queue, and the chat's, have owners of their own.</summary>
public sealed class DirectSends
{
    readonly List<DirectSend> sends = [];

    /// <summary>Whether a text that got no Enter waits for its turn when the connection to its thread was not open, or broke: as long as the thread is
    /// there and has not ended. Not a command or a starting message, which are no use later.</summary>
    /// <param name="writable">This Reframe may write; one that only looks on has no queue.</param>
    public static bool WaitsUnwritten(SentText text, bool writable, bool inReframe, bool runs) => text.NeedsProof && writable && inReframe && runs;

    public DirectSend Begin(HeldMessage message, Action? kept = null)
    {
        var send = new DirectSend(message, kept);
        sends.Add(send);
        return send;
    }

    /// <summary>What is known of a text changed.</summary>
    public void Noted(string sessionId, UnsureDelivery was, UnsureDelivery now)
    {
        foreach (var send in sends.Where(s => s.Message.TargetId == sessionId && s.Record == was)) send.Record = now;
    }

    /// <summary>Its end: the message that goes in the queue for it, or null (it is done, or a stop has kept it already).</summary>
    /// <param name="waits">It was not sent, and waits for its turn.</param>
    /// <param name="unsure">It got its Enter, and is looked for by its record.</param>
    public HeldMessage? End(DirectSend send, bool waits, bool unsure)
    {
        if (!sends.Remove(send) || !waits && !unsure) return null;
        send.Kept?.Invoke();
        return send.Message.With(unsure ? send.Record : null);
    }

    /// <summary>All of them as the next start gets them: what was written as not known, with the time and the process of its Enter; the rest as a
    /// message that waits.</summary>
    /// <param name="asKept">A record as a stop keeps it.</param>
    public List<HeldMessage> Stop(Func<string, UnsureDelivery?, UnsureDelivery?> asKept)
    {
        List<DirectSend> all = [.. sends];
        sends.Clear();
        foreach (var send in all) send.Kept?.Invoke();
        return [.. all.Select(s => s.Message.With(asKept(s.Message.TargetId, s.Record)))];
    }
}
