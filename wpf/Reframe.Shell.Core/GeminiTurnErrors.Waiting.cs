namespace Reframe.Shell.Core;

/// <summary>What waits for a refused thread's limit: Reframe's word to go on, kept over a restart, and how long it is held.</summary>
public sealed partial class GeminiTurnErrors
{
    /// <summary>When the host was last asked whether a thread's limit still holds.</summary>
    readonly Dictionary<string, DateTimeOffset> looked = new(StringComparer.Ordinal);
    static readonly TimeSpan LookEvery = TimeSpan.FromMinutes(5);

    /// <summary>What the thread is told after its reset; null without a limit.</summary>
    public HeldMessage? GoOnLater(string sessionId, string name, DateTimeOffset now) => LimitOf(sessionId) is not { } reset ? null
        : new HeldMessage(sessionId, name, "", "Reframe", GoOn, now.ToUnixTimeMilliseconds(), KeptSince: now.ToUnixTimeMilliseconds(), NotBefore: reset.ToUnixTimeMilliseconds(), GoesOn: true);

    /// <summary>The message as it is kept for the next start: with the limit its thread waits for.</summary>
    public HeldMessage Keep(HeldMessage message, DateTimeOffset now) => message with { NotBefore = LimitedUntil(message.TargetId, now)?.ToUnixTimeMilliseconds() };

    /// <summary>A kept message brings the limit back that its thread waited for.</summary>
    public void Restore(HeldMessage message)
    {
        if (message.NotBefore is { } until) Restore(message.TargetId, DateTimeOffset.FromUnixTimeMilliseconds(until));
    }

    public void Looked(string sessionId, DateTimeOffset now) => looked[sessionId] = now;

    /// <summary>Until when what waits for the thread is held; null when it goes on. Ask: the host is to be asked now. That is now and then,
    /// as a reset credit can end the limit earlier, and once more when the time has come.</summary>
    public (DateTimeOffset? Until, bool Ask) Holds(string sessionId, DateTimeOffset now)
    {
        if (LimitOf(sessionId) is not { } until) return (null, false);
        var last = looked.GetValueOrDefault(sessionId);
        if (now >= until ? last >= until : now - last < LookEvery) return (until > now ? until : null, false);
        Looked(sessionId, now);
        return (until, true);
    }
}
