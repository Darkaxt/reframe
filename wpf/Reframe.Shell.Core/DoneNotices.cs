namespace Reframe.Shell.Core;

/// <summary>The notice that a thread is done waits until it is sure that it is: a client that goes on with a queued message, or
/// that a Stop hook keeps going, ends its turn first and is busy again a moment later. Each thread has one notice waiting at
/// most, for its latest stop.</summary>
/// <param name="grace">How long a stop is given to turn out to be none.</param>
/// <param name="show">Shows the notice for the thread with this id.</param>
public sealed class DoneNotices(Func<Task> grace, Action<string> show)
{
    readonly Dictionary<string, object> waiting = [];
    readonly Dictionary<string, long?> handled = [];

    /// <summary>What the host told of a thread.</summary>
    /// <param name="wanted">Whether a notice would be shown now: a thread the user looks at as it stops needs none.</param>
    public async Task ToldAsync(SessionStatus status, Func<bool> wanted)
    {
        var id = status.SessionId;
        // It went on, or needs the user, which is told by itself.
        if (status.Status is "busy" or "background" or "waiting")
        {
            waiting.Remove(id);
            handled.Remove(id);
        }
        if (status.Notify != "done") return;
        waiting.Remove(id);
        if (handled.TryGetValue(id, out var seen))
        {
            var errorAt = status.Error?.At;
            if (seen == errorAt || seen is null && errorAt is not null)
            {
                handled[id] = errorAt;
                return;
            }
            handled.Remove(id);
        }
        if (!wanted()) return;
        var stop = waiting[id] = new object();
        await grace();
        if (waiting.GetValueOrDefault(id) != stop) return;
        waiting.Remove(id);
        show(id);
    }

    /// <summary>Shows a single immediate failure notice for <paramref name="id"/> using the same <paramref name="wanted"/>
    /// decision and suppressing any pending or arriving done notice for the same failure (#998).</summary>
    public bool ShowNow(string id, long? failureAt, Func<bool> wanted, Action showImmediate)
    {
        if (handled.TryGetValue(id, out var seen) && (seen == failureAt || seen is not null && failureAt is null))
            return false;
        waiting.Remove(id);
        handled[id] = failureAt;
        if (!wanted()) return false;
        showImmediate();
        return true;
    }

    /// <summary>Suppresses the done notice for <paramref name="id"/>'s current failure when another notice covers it.</summary>
    public void Suppress(string id, long? failureAt)
    {
        waiting.Remove(id);
        handled[id] = failureAt;
    }
}
