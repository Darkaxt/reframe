namespace Reframe.Shell.Core;

/// <summary>Whose prompt started a turn, by its text (the host passes the client's UserPromptSubmit hook on).</summary>
public static class SubmittedPrompt
{
    /// <summary>How long before its time a wake-up may come.</summary>
    static readonly TimeSpan WakeMargin = TimeSpan.FromSeconds(5);

    // Reframe's own messages, among them the host's tag on a scheduled job (cron.rs); another thread's; Claude Code's notice of
    // missed jobs, of background work that ended, and a loop's wake-up without a prompt of its own.
    static readonly string[] Others =
        ["[Reframe", "[message from the Reframe thread", "The following one-shot scheduled task", "<task-notification>", "<<"];

    /// <summary>Whether the user sent it: not a scheduled job, a message Reframe typed, or <paramref name="wake"/>, the wake-up the
    /// thread waited on. True when the client does not tell the text.</summary>
    public static bool IsUsers(string? prompt, Wakeup? wake, DateTimeOffset now)
    {
        if (wake is not null && wake.At - now < WakeMargin) return false;
        var text = prompt is null ? "" : PastedText.UnwrapSingle(prompt).Trim();
        return !Others.Any(start => text.StartsWith(start, StringComparison.Ordinal))
            && !(text.Length > 0 && text == wake?.Prompt?.Trim());
    }
}
