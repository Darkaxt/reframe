namespace Reframe.Shell.Core;

/// <summary>Since when each running thread has been idle, for "End idle threads after".</summary>
public sealed class IdleClock
{
    readonly Dictionary<string, DateTimeOffset> since = [];

    /// <summary>The thread is in use now: its idle time starts over.</summary>
    public void Used(string id, DateTimeOffset now) => since[id] = now;

    /// <summary>A thread not seen before (it ran before Reframe started) counts from when it was last used, so a restart
    /// does not start every thread's time over. One already seen keeps its time.</summary>
    public void Start(string id, DateTimeOffset lastUsed, DateTimeOffset now) => since.TryAdd(id, lastUsed < now ? lastUsed : now);

    /// <summary>How long the thread has been idle; null for one not seen yet (<see cref="Start"/>).</summary>
    public TimeSpan? IdleFor(string id, DateTimeOffset now) => since.TryGetValue(id, out var at) ? now - at : null;

    /// <summary>Forgets the threads that run no more.</summary>
    public void Keep(Func<string, bool> runs)
    {
        foreach (var id in since.Keys.Where(id => !runs(id)).ToList()) since.Remove(id);
    }
}
