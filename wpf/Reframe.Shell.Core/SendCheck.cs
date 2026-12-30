namespace Reframe.Shell.Core;

/// <summary>Why nothing may go in now.</summary>
/// <param name="Until">Its provider's limit is reached, and takes requests again then.</param>
/// <param name="Unwanted">What was to be sent is not to be sent any more, or not now: nothing is wrong with the client.</param>
/// <param name="Screen">Its client shows something else than its prompt, or what is not known: the rows of it for the log (<see cref="ClientScreen.LogRows"/>).</param>
public sealed record NotNow(string Why, DateTimeOffset? Until = null, bool Unwanted = false, IReadOnlyList<string>? Screen = null);

/// <summary>The one question right before each key that sends, a paste and every Enter: asked after the last look at the screen, with no wait between
/// it and the key (<see cref="PromptTyper"/>). All of it can change while a text is read in or an Enter is waited for: the limit (#941), the
/// sign-in (#996), and that the run, its task and its thread are the live ones, not those of when it began (#972).</summary>
/// <param name="limited">Until when the thread's provider takes nothing; null when it does.</param>
/// <param name="signedOut">That its provider's sign-in is lost, in words; null when it is not.</param>
/// <param name="unwanted">Why it is not to be sent any more; null when it is.</param>
public sealed class SendCheck(Func<DateTimeOffset?> limited, Func<string?> signedOut, Func<string?> unwanted)
{
    /// <summary>Whether its thread's pause holds a text: every one, however it is sent (#1015). Not the pause request itself nor Continue
    /// (<paramref name="exempt"/>); not a command, but for a goal, which would send the thread back to work; nor a new Gemini thread's starting message
    /// (<paramref name="starts"/>): its handshake finishes, and its first prompt then waits in its queue.</summary>
    public static bool HeldByPause(SentText text, bool paused, bool exempt, bool starts) =>
        paused && !exempt && !(starts && text.Text == SentText.Starting) && (!text.IsCommand || text.Text.StartsWith("/goal", StringComparison.Ordinal));

    /// <summary>Null when the text may go in. A command goes in also without a sign-in and behind a limit: it is how they end.</summary>
    public NotNow? Ask(SentText text) =>
        unwanted() is { } why ? new(why, Unwanted: true)
        : text.IsCommand ? null
        : signedOut() is { } lost ? new(lost)
        : limited() is { } until ? new($"its provider's usage limit is reached until {until.LocalDateTime:HH:mm}", until)
        : null;
}
