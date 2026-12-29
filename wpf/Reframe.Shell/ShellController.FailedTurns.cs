using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Threads whose last turn ended in an API error: shown in their row, told once to who waits for them
/// (<see cref="PassLastTurnAsync"/>), and what is meant for ChatGPT threads waits while the sign-in is lost.</summary>
sealed partial class ShellController
{
    /// <summary>Of a thread that ended since, too.</summary>
    readonly Dictionary<string, TurnFailure> turnFailures = [];
    /// <summary>Thread and who was told of its error → that error's time.</summary>
    readonly Dictionary<(string Thread, string To), long> failuresTold = [];
    readonly SignInHold signInHold = new();

    public TurnFailure? TurnFailureOf(string sessionId) => (Fixture?.TurnFailures ?? turnFailures).GetValueOrDefault(sessionId);

    /// <summary>Of a status the host told: an error, or that the thread went on since.</summary>
    void TurnFailureChanged(SessionStatus status)
    {
        var id = status.SessionId;
        var provider = State.Sessions.TryGetValue(id, out var record) ? record.Launch.Provider ?? "chatgpt" : null;
        if (status.Error is { } error)
        {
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
            if (status.Notify == "done" && provider is not null)
            {
                if (provider == "chatgpt")
                {
                    var held = signInHold.Holds(DateTimeOffset.Now);
                    signInHold.Over();
                    ScheduleSignInHoldExpiry();
                    if (held)
                    {
                        SyncLoginWatch();
                        ProxyChanged?.Invoke();
                    }
                }
                else if (provider == "anthropic" && claudeSignInHold.Holds(DateTimeOffset.Now))
                {
                    claudeSignInHold.Over();
                    ProxyChanged?.Invoke();
                }
                else if (provider == "gemini" && geminiSignInHold.Holds(DateTimeOffset.Now))
                {
                    geminiSignInHold.Over();
                    ScheduleSignInHoldExpiry();
                    ProxyChanged?.Invoke();
                }
            }
            if (status.Status == "ended" || !turnFailures.Remove(id)) return;
        }
        // An auditor's error is read there by who waits for its verdict.
        WriteThreadMap();
        foreach (var window in windows.Values) window.BackgroundWorkChanged([id]);
    }

    /// <summary>Whether this thread was not told yet of the error the other stands at.</summary>
    bool FirstTold(string sessionId, string to)
    {
        if (TurnFailureOf(sessionId) is not { } error) return true;
        if (failuresTold.GetValueOrDefault((sessionId, to)) == error.At) return false;
        failuresTold[(sessionId, to)] = error.At;
        return true;
    }

    /// <summary>A text for a ChatGPT thread while the sign-in is lost: kept. Null when it can go in.</summary>
    Typed? SignedOut(string sessionId, string text, bool requeue, bool theirs) =>
        !text.StartsWith('/') && (State.Sessions.GetValueOrDefault(sessionId)?.Launch.Provider ?? "chatgpt") == "chatgpt" && Fixture is null
            && proxyAt is not null && signInHold.Holds(DateTimeOffset.Now)
            ? Kept(sessionId, text, requeue, theirs, "ChatGPT is not signed in") : null;
}
