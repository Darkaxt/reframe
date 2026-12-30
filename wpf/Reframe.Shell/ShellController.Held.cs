using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Reframe's messages held for a thread while its prompt seems to hold the user's unsent text: the tiles'
/// "N waiting · let in" mark and its click.</summary>
sealed partial class ShellController
{
    /// <summary>The threads' marks of messages held for the user's prompt (<see cref="HeldForUserCount"/>), as shown.</summary>
    readonly Dictionary<string, int> heldShown = new();

    void SaveHeld()
    {
        try
        {
            HeldMessages.Save(HeldFile, Held);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"held messages not saved: {e.Message}");
        }
    }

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
        LetIn(sessionId);
    }

    void LetIn(string sessionId)
    {
        foreach (var run in pendingRuns.Values.Where(r => !r.Busy && r.Task.TargetThreadId == sessionId).OrderBy(r => r.Order).ToList())
            _ = AdvanceAsync(run);
        ShowHeldForUser();
    }

    /// <summary>How long after the user's last key a held thread's prompt is looked at (its client has drawn the key by
    /// then), and how often again while it still holds something.</summary>
    static readonly TimeSpan PromptSettled = TimeSpan.FromSeconds(10), PromptRecheck = TimeSpan.FromMinutes(1);

    /// <summary>When each held thread's prompt was last looked at.</summary>
    readonly Dictionary<string, DateTimeOffset> promptSeen = new();

    /// <summary>The keys can say a prompt holds the user's text when it is empty (Up then Down, a digit that answered a
    /// hint): the messages held for it would wait until the user's next Enter. The prompt on the thread's screen
    /// decides: seen empty twice (<see cref="InputGuard.FreeIfEmptyAsync"/>), they go in. Also what waits outside the
    /// thread's queue (a warning's note, a goal, a rename), and a move to a new client.</summary>
    void CheckHeldPrompts(DateTimeOffset now)
    {
        var held = heldShown.Keys.Union(InputGuard.Awaited()).Union(clientWaitsForPrompt).ToList();
        foreach (var gone in promptSeen.Keys.Except(held).ToList()) promptSeen.Remove(gone);
        foreach (var id in held)
        {
            if (!PromptOnScreen(id)) continue;
            if (InputGuard.LastUserKey(id) is not { } key || now - key < PromptSettled
                || promptSeen.TryGetValue(id, out var seen) && seen > key + PromptSettled && now - seen < PromptRecheck) continue;
            promptSeen[id] = now;
            _ = LetInIfEmptyAsync(id);
        }
    }

    async Task LetInIfEmptyAsync(string sessionId)
    {
        if (!await InputGuard.FreeIfEmptyAsync(sessionId, PromptIsEmptyAsync, PromptSettled) || Quitting) return;
        TaskLog($"{sessionId}: its prompt is empty on screen: what waited for it goes on");
        LetIn(sessionId);
    }

    /// <summary>Whether the thread's prompt can be read off its screen (<see cref="PromptScreen"/>): Claude Code's; agy draws its own in
    /// another way.</summary>
    public bool PromptOnScreen(string sessionId) => State.Sessions.GetValueOrDefault(sessionId) is { } record && record.Launch.Provider != "gemini";

    /// <summary>Whether the thread's prompt is seen empty on its screen; false when that cannot be told, or the shell quits.</summary>
    async Task<bool> PromptIsEmptyAsync(string sessionId)
    {
        if (Quitting || !PromptOnScreen(sessionId)) return false;
        return await ScreenOfAsync(sessionId) is var (data, rows) && !Quitting && PromptScreen.IsEmpty(data, rows);
    }

    /// <summary>The thread's screen as it is now; null when it cannot be read.</summary>
    async Task<(string Data, int Rows)?> ScreenOfAsync(string sessionId)
    {
        if (ConnectionOf(sessionId) is not { IsOpen: true, IsObserver: false } connection || !Runs(sessionId)) return null;
        var view = connection.CreateView(sessionId);
        var screen = new TaskCompletionSource<(string Data, int Rows)>(TaskCreationOptions.RunContinuationsAsynchronously);
        view.Snapshot += (data, _, rows) => screen.TrySetResult((data, rows));
        try
        {
            await view.OpenAsync();
            return await screen.Task.WaitAsync(TimeSpan.FromSeconds(5));
        }
        catch (Exception e)
        {
            TaskLog($"{sessionId}: its prompt was not read: {e.Message}");
            return null;
        }
        finally
        {
            view.Close();
        }
    }
}
