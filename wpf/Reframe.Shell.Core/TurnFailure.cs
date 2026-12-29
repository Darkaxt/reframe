using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>The API error a thread's last turn ended in, as the host tells it (<c>turnError</c>) until its next turn.</summary>
/// <param name="SignIn">Its provider's sign-in is lost.</param>
/// <param name="At">When (ms since 1970).</param>
public sealed partial record TurnFailure(string Text, bool SignIn, long At)
{
    [GeneratedRegex(@"[\w.+-]+@[\w-]+\.[\w.-]+")] private static partial Regex Mail();
    [GeneratedRegex(@"\b(?=[\w-]*\d)[\w-]{32,}\b")] private static partial Regex Secret();

    public static TurnFailure? From(JsonNode? node) =>
        (string?)node?["text"] is { Length: > 0 } text ? new(Masked(text), (bool?)node["signIn"] == true, (long?)node["at"] ?? 0) : null;

    /// <summary>It goes to other threads and in the log: without addresses and keys.</summary>
    static string Masked(string text) => Secret().Replace(Mail().Replace(text, "…@…"), "…");

    /// <summary>A row's and a tile's line.</summary>
    public string Line => $"Stopped on an error: {Text}";

    public JsonObject ToJson() => new() { ["text"] = Text, ["signIn"] = SignIn, ["at"] = At };

    /// <summary>For the thread it is listed under, which waits for its report.</summary>
    /// <param name="whose">"you opened" or "listed under you".</param>
    /// <param name="provider">The thread's, as it was launched.</param>
    /// <param name="lastTurn">Its last turn, or null.</param>
    public string Report(string thread, string whose, string? provider, string? lastTurn) =>
        $"[Reframe: the thread \"{thread}\" {whose} stopped on an error, without a report: \"{Text}\". {Advice(thread, provider)}"
        + (lastTurn is null ? " read_thread shows what it did.]" : $" Its last turn follows; read_thread shows more.]\n\n{lastTurn}");

    /// <summary>For another thread that asked it something.</summary>
    public string Answer(string thread, string? provider) =>
        $"[Reframe: the thread \"{thread}\" stopped on an error before it answered your message: \"{Text}\". {Advice(thread, provider)}]";

    string Advice(string thread, string? provider) => (SignIn, provider ?? "chatgpt") switch
    {
        (true, "chatgpt") => "The owner has to sign in to ChatGPT first (the ChatGPT button at the top right of Reframe); messages for it wait until then.",
        (true, "gemini") => "The owner has to sign in to Gemini first (the Gemini button at the top right of Reframe, or agy login in a terminal); messages for it wait until then.",
        (true, _) => "The owner has to sign in to Claude first (the Claude button at the top right of Reframe, or /login in that thread).",
        _ => $"It waits at its prompt. Tell it to go on with message_thread to \"{thread}\", or give the work to another thread.",
    };

    /// <summary>Whether an error line is a known provider sign-in failure (matches <c>reframe-sessions</c> <c>TurnError::of</c>).</summary>
    public static bool IsSignInError(string? text) =>
        text is { Length: > 0 } && (
            text.Contains("authentication_failed", StringComparison.OrdinalIgnoreCase)
            || text.Contains("not authenticated", StringComparison.OrdinalIgnoreCase)
            || text.Contains("unauthenticated", StringComparison.OrdinalIgnoreCase)
            || text.Contains("run /login", StringComparison.OrdinalIgnoreCase));

    /// <summary>Builds the single notice for a failure: a known sign-in failure (already recorded or recognized in
    /// <paramref name="errorText"/>) always produces the provider's sign-in instruction rather than a general fallback.</summary>
    public static string NoticeFor(TurnFailure? recorded, string? errorText, string thread, string whose, string? provider,
        bool isParent, string? lastTurn, Func<string> generalFallback)
    {
        var failure = recorded is { SignIn: true } ? recorded
            : IsSignInError(errorText) ? new TurnFailure(Masked(errorText!.Trim()), SignIn: true, At: recorded?.At ?? 0)
            : null;
        if (failure is not null)
            return isParent ? failure.Report(thread, whose, provider, lastTurn) : failure.Answer(thread, provider);
        return generalFallback();
    }
}

/// <summary>Tracks which thread-error notices have already been sent so every teller goes through one place and no
/// order of events sends a duplicate or claims the slot with the wrong text (#970).</summary>
public sealed class TurnFailureNotices
{
    readonly Dictionary<(string Thread, string To), long> toldAt = [];
    readonly HashSet<(string Thread, string To)> toldPending = [];

    /// <summary>Claims the single notice for <paramref name="sessionId"/> → <paramref name="to"/> and returns its text,
    /// or null when this failure was already told to <paramref name="to"/>.</summary>
    public string? Claim(string sessionId, string to, TurnFailure? recorded, string? errorText, string thread,
        string whose, string? provider, bool isParent, string? lastTurn, Func<string> generalFallback)
    {
        var key = (sessionId, to);
        if (recorded is not null)
        {
            if (toldAt.TryGetValue(key, out var at) && at == recorded.At) return null;
            if (toldPending.Remove(key))
            {
                toldAt[key] = recorded.At;
                return null;
            }
            toldAt[key] = recorded.At;
        }
        else if (!toldPending.Add(key))
        {
            return null;
        }
        return TurnFailure.NoticeFor(recorded, errorText, thread, whose, provider, isParent, lastTurn, generalFallback);
    }

    /// <summary>Clears any pending (pre-hook) notice claims for <paramref name="sessionId"/> once it moves on to a new turn.</summary>
    public void ClearPending(string sessionId) => toldPending.RemoveWhere(k => k.Thread == sessionId);
}

/// <summary>Whether what is meant for a provider's threads waits because its sign-in is lost: held from a refusal or a
/// signed-out check until a fresh check made after the refusal confirms signed in, or a main turn on that provider
/// begun after the refusal ends without error.</summary>
public sealed class SignInHold
{
    /// <summary>A check may say signed in although requests were just refused: so long that is not believed, unless a turn ends well.</summary>
    public static readonly TimeSpan Doubt = TimeSpan.FromMinutes(10);

    DateTimeOffset? lostAt;
    bool seenOut;
    long refusalGen;
    readonly Dictionary<string, long> activeMainTurns = new(StringComparer.Ordinal);

    public bool Holds(DateTimeOffset now) => lostAt is { } at && (seenOut || now - at < Doubt);

    /// <summary>Whether a status check (or certain refusal) confirmed the provider is signed out.</summary>
    public bool Confirmed => seenOut && lostAt is not null;

    /// <summary>When a temporary hold (not yet confirmed signed out) expires on its own, or null when it is not held,
    /// has already run out, or holds until cleared.</summary>
    public DateTimeOffset? ExpiresAt(DateTimeOffset now) => lostAt is { } at && !seenOut && now - at < Doubt ? at + Doubt : null;

    /// <summary>Ends a temporary hold whose <see cref="Doubt"/> has passed; returns true only when it actually ended.</summary>
    public bool Expire(DateTimeOffset now)
    {
        if (lostAt is not { } at || seenOut || now - at < Doubt) return false;
        Over();
        return true;
    }

    /// <summary>The earliest upcoming temporary expiry among <paramref name="holds"/> at <paramref name="now"/>, or null.</summary>
    public static DateTimeOffset? NextExpiry(DateTimeOffset now, params SignInHold[] holds)
    {
        DateTimeOffset? earliest = null;
        foreach (var hold in holds)
            if (hold.ExpiresAt(now) is { } at && (earliest is null || at < earliest)) earliest = at;
        return earliest;
    }

    /// <summary>A thread's turn was refused for it. When <paramref name="certain"/> is true (no separate status check
    /// follows), the hold stays until a qualifying turn ends well or sign-in succeeds.</summary>
    public void Refused(DateTimeOffset now, bool certain = false)
    {
        lostAt = now;
        refusalGen++;
        if (certain) seenOut = true;
    }

    /// <summary>What a check of the provider said. When a check first puts the provider on hold, turns already running
    /// count as begun before the loss (once per loss, not on repeated checks). A positive answer ends a confirmed hold
    /// only when the check started at or after the latest loss (<paramref name="startedAt"/>).</summary>
    public void Checked(bool signedIn, DateTimeOffset now, DateTimeOffset? startedAt = null)
    {
        if (!signedIn)
        {
            if (lostAt is null)
            {
                lostAt = now;
                refusalGen++;
            }
            seenOut = true;
        }
        else if (seenOut && (lostAt is null || (startedAt ?? now) >= lostAt.Value))
        {
            Over();
        }
    }

    /// <summary>Applies the outcome of an interactive sign-in command: cancelled, timed out, failed to start or non-zero
    /// exit leaves the state untouched. Only exit 0 paired with a fresh check made after the refusal ends the hold.</summary>
    public bool LoginFinished(int? exitCode, bool? freshCheck, DateTimeOffset now, DateTimeOffset? checkStartedAt = null)
    {
        if (exitCode != 0) return false;
        if (freshCheck == false)
        {
            Checked(false, now, checkStartedAt);
            return false;
        }
        if (freshCheck != true) return false;
        if (lostAt is { } at && (checkStartedAt ?? now) < at) return false;
        Over();
        return true;
    }

    /// <summary>Follows a session's status on this provider so only a main turn that began after the latest refusal and
    /// ended without error ends the hold (#968). Background completions (background → idle) and turns started before
    /// the refusal do not end it. Returns true when this status ended the hold.</summary>
    public bool ObserveSession(string sessionId, SessionStatus? before, SessionStatus status, bool fromList = false)
    {
        if (fromList)
        {
            // A snapshot of work already running when Reframe connects is never proof of a post-loss turn (#968).
            if (status.Status == "busy" && !activeMainTurns.ContainsKey(sessionId))
                activeMainTurns[sessionId] = -1;
            return false;
        }
        if (status.Status == "busy")
        {
            if (!activeMainTurns.ContainsKey(sessionId))
                activeMainTurns[sessionId] = refusalGen;
            return false;
        }
        if (status.Status == "waiting") return false;
        var hadTurn = activeMainTurns.Remove(sessionId, out var turnGen);
        if (status.Error is not null || status.Status == "ended" || before?.Status == "background") return false;
        if (status.Notify == "done" && hadTurn && turnGen == refusalGen && lostAt is not null)
        {
            Over();
            return true;
        }
        return false;
    }

    /// <summary>Clears the hold.</summary>
    public void Over()
    {
        lostAt = null;
        seenOut = false;
    }
}
