namespace Reframe.Shell.Core;

/// <summary>A message that got its Enter, after which its thread's screen did not tell what became of it (<see cref="Delivery.Unsure"/>). It is neither
/// delivered nor typed again until one of these tells: the client says it took it, its prompt is seen, or the conversation holds it (#929).</summary>
/// <param name="Text">All that was typed in: one or more messages together.</param>
/// <param name="Since">When it got its Enter.</param>
/// <param name="Client">The process that got it: the screen of a later one says nothing about it.</param>
/// <param name="Entered">False when Reframe stopped with the text pasted and maybe without its Enter.</param>
public sealed record UnsureDelivery(SentText Text, DateTimeOffset Since, int Client = 0, bool Entered = true)
{
    /// <summary>NotSent: it stands in the prompt still, or never got there.</summary>
    public enum Verdict { Wait, Arrived, NotSent, Unknown }

    /// <summary>How long it is looked for. After that whoever sent it is told that it is not known.</summary>
    public static readonly TimeSpan GivesUp = TimeSpan.FromMinutes(10);

    /// <summary>What the client takes the time of a message from can be a little earlier.</summary>
    static readonly TimeSpan Clocks = TimeSpan.FromSeconds(2);

    /// <param name="look">Its thread's screen now; null when it cannot be read or that client does not run any more.</param>
    /// <param name="said">What the conversation holds of its user's messages, and what its client has in its queue.</param>
    public Verdict On(ClientScreen.Look? look, IEnumerable<(string Text, DateTimeOffset At)> said, DateTimeOffset now)
    {
        if (said.Any(s => s.At >= Since - Clocks && Text.IsIn(s.Text))) return Verdict.Arrived;
        if (look is { At: Standing.Prompt, Text.Length: 0 }) return Entered ? Verdict.Arrived : Verdict.NotSent;
        if (look is { } prompt && Text.StandsIn(prompt)) return Verdict.NotSent;
        return now - Since >= GivesUp ? Verdict.Unknown : Verdict.Wait;
    }

    /// <summary>The user's messages of a conversation and its client's queue, with their times, also those Reframe typed in.</summary>
    public static List<(string Text, DateTimeOffset At)> SaidIn(TranscriptModel model) =>
        [.. model.Items.OfType<UserMessageItem>().Select(u => (u.Text, u.Timestamp)).Concat(model.Queued.Select(q => (q.Text, q.Timestamp)))
            .Select(s => (s.Text, At: ChatDrafts.Time(s.Timestamp))).Where(s => s.At is not null).Select(s => (s.Text, s.At!.Value))];

    /// <summary>For whoever sent it, once it is given up.</summary>
    public static string NotKnown(string threadName) =>
        $"[Reframe: it is not known whether your message to \"{threadName}\" arrived: it was typed in, but the thread did not show that it was taken. Look with read_thread before you send it again.]";
}
