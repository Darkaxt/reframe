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
        (true, "gemini") => "The owner has to sign in to Gemini first, in that thread's terminal.",
        (true, _) => "The owner has to sign in to Claude first (/login in that thread).",
        _ => $"It waits at its prompt. Tell it to go on with message_thread to \"{thread}\", or give the work to another thread.",
    };
}

/// <summary>Whether what is meant for ChatGPT threads waits, as the proxy's sign-in is lost: each message would only be used up on the
/// same error. Held from a refusal, or a check that says signed out, until a check says signed in.</summary>
public sealed class SignInHold
{
    /// <summary>A check may say signed in although requests were just refused: so long that is not believed, unless a turn ends well.</summary>
    public static readonly TimeSpan Doubt = TimeSpan.FromMinutes(10);

    DateTimeOffset? lostAt;
    bool seenOut;

    public bool Holds(DateTimeOffset now) => lostAt is { } at && (seenOut || now - at < Doubt);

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
    /// follows), the hold stays until a turn ends well or sign-in succeeds.</summary>
    public void Refused(DateTimeOffset now, bool certain = false)
    {
        lostAt = now;
        if (certain) seenOut = true;
    }

    /// <summary>What a check of the proxy said.</summary>
    public void Checked(bool signedIn, DateTimeOffset now)
    {
        if (!signedIn)
        {
            lostAt ??= now;
            seenOut = true;
        }
        else if (seenOut) Over();
    }

    /// <summary>Signed in from Reframe, or a ChatGPT thread's turn ended well.</summary>
    public void Over()
    {
        lostAt = null;
        seenOut = false;
    }
}
