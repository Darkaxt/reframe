using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Threads whose last turn ended in an API error: shown in their row, told once to who waits for them
/// (<see cref="PassLastTurnAsync"/>), and what is meant for ChatGPT threads waits while the sign-in is lost.</summary>
sealed partial class ShellController
{
    /// <summary>Of a thread that ended since, too.</summary>
    readonly Dictionary<string, TurnFailure> turnFailures = [];
    readonly TurnFailureNotices failureNotices = new();
    readonly SignInHold signInHold = new();

    public TurnFailure? TurnFailureOf(string sessionId) => (Fixture?.TurnFailures ?? turnFailures).GetValueOrDefault(sessionId);

    /// <summary>Confirmed Gemini sign-out: holds queued messages and tasks until sign-in or a qualifying turn (#975).</summary>
    bool GeminiSignOutHolds => Fixture is null && geminiSignInHold.Confirmed;

    bool SignInBlocks(SessionRecord record) => (record.Launch.Provider ?? "chatgpt") switch
    {
        "chatgpt" => ProxyHolds,
        "gemini" => GeminiSignOutHolds,
        _ => false,
    };

    SignInHold? HoldOf(string? provider) => provider switch
    {
        "chatgpt" => signInHold,
        "anthropic" => claudeSignInHold,
        "gemini" => geminiSignInHold,
        _ => null,
    };

    /// <summary>Of a status the host told: an error, or that the thread went on since.</summary>
    void TurnFailureChanged(SessionStatus status, SessionStatus? before, bool fromList)
    {
        var id = status.SessionId;
        var provider = State.Sessions.TryGetValue(id, out var record) ? record.Launch.Provider ?? "chatgpt" : null;
        var hold = HoldOf(provider);
        if (status.Error is { } error)
        {
            hold?.ObserveSession(id, before, status, fromList);
            if (turnFailures.GetValueOrDefault(id) == error) return;
            turnFailures[id] = error;
            TaskLog($"{id}: its turn ended in an error: {error.Text}");
            if (error.SignIn && provider is not null)
            {
                if (provider == "chatgpt")
                {
                    signInHold.Refused(DateTimeOffset.Now);
                    ScheduleSignInHoldExpiry();
                    SyncLoginWatch();
                    ProxyChanged?.Invoke();
                    if (proxy.State == Core.ProxyState.Up) _ = CheckSignInAsync();
                }
                else if (provider == "anthropic")
                {
                    claudeSignInHold.Refused(DateTimeOffset.Now, certain: true);
                    ProxyChanged?.Invoke();
                }
                else if (provider == "gemini")
                {
                    geminiSignInHold.Refused(DateTimeOffset.Now);
                    ScheduleSignInHoldExpiry();
                    ProxyChanged?.Invoke();
                    _ = CheckGeminiSignInAsync();
                }
            }
        }
        else
        {
            if (status.Status == "busy") failureNotices.ClearPending(id);
            var cleared = hold?.ObserveSession(id, before, status, fromList) == true;
            if (cleared)
            {
                if (provider == "chatgpt")
                {
                    ScheduleSignInHoldExpiry();
                    SyncLoginWatch();
                    ProxyChanged?.Invoke();
                }
                else if (provider == "anthropic")
                {
                    ProxyChanged?.Invoke();
                }
                else if (provider == "gemini")
                {
                    ScheduleSignInHoldExpiry();
                    ProxyChanged?.Invoke();
                }
            }
            var removed = status.Status != "ended" && turnFailures.Remove(id);
            if (removed) failureNotices.ClearPending(id);
            if (!cleared && !removed) return;
        }
        // An auditor's error is read there by who waits for its verdict.
        WriteThreadMap();
        foreach (var window in windows.Values) window.BackgroundWorkChanged([id]);
    }

    /// <summary>Claims the single failure notice for <paramref name="to"/> about <paramref name="child"/> through one
    /// place so known sign-in failures always get the sign-in instruction and no order of events sends a duplicate (#970).</summary>
    string? ClaimFailureNotice(SessionRecord child, string to, string? errorText, bool isParent, string? lastTurn, Func<string> generalFallback) =>
        failureNotices.Claim(child.Id, to, TurnFailureOf(child.Id), errorText,
            StateValues.SessionLabel(child.Name, child.ClaudeName, child.Cwd),
            child.OpenedBy == to ? "you opened" : "listed under you",
            child.Launch.Provider, isParent, lastTurn, generalFallback);

    /// <summary>Whether this thread was not told yet of the error the other stands at.</summary>
    bool FirstTold(string sessionId, string to) =>
        failureNotices.Claim(sessionId, to, TurnFailureOf(sessionId), null, "", "", null, true, null, () => "") is not null;

    /// <summary>A text for a ChatGPT or confirmed-signed-out Gemini thread while its sign-in is lost: kept. Null when it can go in.</summary>
    Typed? SignedOut(string sessionId, string text, bool requeue, bool theirs)
    {
        if (text.StartsWith('/') || Fixture is not null) return null;
        var provider = State.Sessions.GetValueOrDefault(sessionId)?.Launch.Provider ?? "chatgpt";
        if (provider == "chatgpt" && proxyAt is not null && signInHold.Holds(DateTimeOffset.Now))
            return Kept(sessionId, text, requeue, theirs, "ChatGPT is not signed in");
        if (provider == "gemini" && GeminiSignOutHolds)
            return Kept(sessionId, text, requeue, theirs, "Gemini is not signed in");
        return null;
    }
}
