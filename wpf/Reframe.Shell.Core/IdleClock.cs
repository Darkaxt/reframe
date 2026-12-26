namespace Reframe.Shell.Core;

/// <summary>Since when each running thread has been idle, for "End idle threads after".</summary>
public sealed class IdleClock
{
    readonly Dictionary<string, DateTimeOffset> since = [];

    /// <summary>The thread is in use now: its idle time starts over.</summary>
    public void Used(string id, DateTimeOffset now) => since[id] = now;

    /// <summary>How long the thread has been idle. One not seen before (it ran before Reframe started) counts from
    /// <paramref name="lastUsed"/>, so a restart does not start every thread's time over; null counts from now.</summary>
    public TimeSpan IdleFor(string id, Func<DateTimeOffset?> lastUsed, DateTimeOffset now)
    {
        if (!since.TryGetValue(id, out var at)) since[id] = at = lastUsed() is { } used && used < now ? used : now;
        return now - at;
    }

    /// <summary>Forgets the threads that run no more.</summary>
    public void Keep(Func<string, bool> runs)
    {
        foreach (var id in since.Keys.Where(id => !runs(id)).ToList()) since.Remove(id);
    }
}
