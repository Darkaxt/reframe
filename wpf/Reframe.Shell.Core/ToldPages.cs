namespace Reframe.Shell.Core;

/// <summary>The sales pages each thread's client asked for and the user was told of, for as long as its process runs:
/// each is told once, whatever became of its notice since (dismissed, opened, or no longer among the earlier warnings).</summary>
public sealed class ToldPages
{
    /// <summary>Pages kept per thread. A client knows a handful; past this many, a thread's further pages are not told.</summary>
    public const int PerThread = 100;

    readonly Dictionary<string, Dictionary<string, MonitorWarning>> threads = [];

    /// <summary>Whether to tell of it now: its thread asked for no such page before.</summary>
    public bool Add(MonitorWarning page)
    {
        if (!threads.TryGetValue(page.SessionId, out var pages)) threads[page.SessionId] = pages = [];
        return pages.Count < PerThread && pages.TryAdd(page.Id, page);
    }

    /// <summary>The page of a notice, for a click on it.</summary>
    public MonitorWarning? Find(string id) => threads.Values.Select(pages => pages.GetValueOrDefault(id)).FirstOrDefault(page => page is not null);

    /// <summary>The thread's process ended, or another one starts.</summary>
    public void Forget(string sessionId) => threads.Remove(sessionId);
}
