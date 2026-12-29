namespace Reframe.Shell.Core;

/// <summary>Tells when the user themselves sent a thread something, which makes Reframe's word to go on with the old task obsolete (#940). Their
/// Enter alone does not tell: it can go to a menu or an empty prompt. The turn that follows does, and writing or changing a draft never.</summary>
public sealed class UserTurns
{
    /// <summary>How soon after the Enter that turn starts.</summary>
    static readonly TimeSpan Follows = TimeSpan.FromSeconds(10);

    readonly Dictionary<string, DateTimeOffset> entered = new(StringComparer.Ordinal);
    readonly Dictionary<string, int> turns = new(StringComparer.Ordinal);
    readonly Dictionary<string, DateTimeOffset> sent = new(StringComparer.Ordinal);

    /// <summary>The user pressed Enter in the thread's terminal, and what it did is not known yet.</summary>
    public void Entered(string sessionId, DateTimeOffset now) => entered[sessionId] = now;

    /// <summary>Whether it is still not known.</summary>
    public bool Pending(string sessionId) => entered.ContainsKey(sessionId);

    /// <summary>Reframe's own message got its Enter: the turn that follows is that one's.</summary>
    public void NotTheirs(string sessionId) => entered.Remove(sessionId);

    /// <summary>The thread began to work, or ended a turn. True when that is what the user sent.</summary>
    public bool Worked(string sessionId, DateTimeOffset now) => entered.Remove(sessionId, out var at) && now - at < Follows && Sent(sessionId, now);

    /// <summary>The client tells that it took a prompt; <paramref name="prompt"/> is null when it does not tell which. True when it is the user's.</summary>
    public bool Submitted(string sessionId, string? prompt, Wakeup? wake, DateTimeOffset now) =>
        prompt is null ? Worked(sessionId, now) : SubmittedPrompt.IsUsers(prompt, wake, now) && Sent(sessionId, now);

    /// <summary>What the user sent was taken for certain.</summary>
    public bool Sent(string sessionId, DateTimeOffset now)
    {
        entered.Remove(sessionId);
        sent[sessionId] = now;
        turns[sessionId] = Count(sessionId) + 1;
        return true;
    }

    /// <summary>Found out late: what the user sent at <paramref name="since"/> has arrived. True when nothing told so before. It is no new turn
    /// now: what was begun since then can be of that one.</summary>
    public bool Arrived(string sessionId, DateTimeOffset since)
    {
        if (sent.TryGetValue(sessionId, out var at) && at >= since) return false;
        sent[sessionId] = since;
        return true;
    }

    /// <summary>How many times the user sent something: what was begun before is of an old turn when this has changed.</summary>
    public int Count(string sessionId) => turns.GetValueOrDefault(sessionId);
}
