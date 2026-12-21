using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Reframe's messages held for a thread while its prompt seems to hold the user's unsent text: the tiles'
/// "N waiting · let in" mark and its click.</summary>
sealed partial class ShellController
{
    /// <summary>The threads' marks of messages held for the user's prompt (<see cref="HeldForUserCount"/>), as shown.</summary>
    readonly Dictionary<string, int> heldShown = new();

    /// <summary>How many runs wait in a thread because its prompt seems to hold the user's unsent text.</summary>
    public int HeldForUserCount(string sessionId) =>
        InputGuard.UserOwns(sessionId) ? pendingRuns.Values.Count(r => r.WaitedForUser && r.Task.TargetThreadId == sessionId) : 0;

    /// <summary>Tells the windows where the number of messages held for the user's prompt changed.</summary>
    void ShowHeldForUser()
    {
        // Only while the prompt is still the user's.
        var counts = pendingRuns.Values.Where(r => r.WaitedForUser).GroupBy(r => r.Task.TargetThreadId)
            .Where(g => InputGuard.UserOwns(g.Key)).ToDictionary(g => g.Key, g => g.Count());
        foreach (var id in heldShown.Keys.Union(counts.Keys).ToList())
        {
            var count = counts.GetValueOrDefault(id);
            if (heldShown.GetValueOrDefault(id) == count) continue;
            if (count == 0) heldShown.Remove(id);
            else heldShown[id] = count;
            foreach (var window in windows.Values) window.HeldForUser(id, count);
        }
    }

    /// <summary>The tile's "let in": the user says the prompt is theirs no more (Reframe follows it from the keys only,
    /// which can be wrong), so the messages held for it go in now.</summary>
    public void ReleaseUserHold(string sessionId)
    {
        TaskLog($"{sessionId}: the user let in the messages held for its prompt");
        InputGuard.ReleaseDraft(sessionId);
        foreach (var run in pendingRuns.Values.Where(r => !r.Busy && r.Task.TargetThreadId == sessionId).OrderBy(r => r.Order).ToList())
            _ = AdvanceAsync(run);
        ShowHeldForUser();
    }
}
