using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Why a message waits, and what happens next.</summary>
public sealed record WaitReason(string Why, string Next);

/// <summary>A message that is not typed in: whom that is told, when and how (#1120).</summary>
public static class MessageWaits
{
    /// <summary>How long something holds a message before its sender is told.</summary>
    public static readonly TimeSpan NoticeAfter = TimeSpan.FromMinutes(2);

    /// <summary>What happens with a thread whose client is not at its free prompt. Nobody is told to end it: what stands there may be the user's.</summary>
    /// <param name="shown">Whether the user was shown a notification of it.</param>
    public static string NotAtPrompt(bool shown) => $"Reframe looks again every minute, for up to 12 hours in all, and delivers once its prompt is free. The user {(shown ? "was shown a notification and " : "")}"
        + "can look in the thread's terminal. Until then you can wait or give the work to another thread.";

    /// <summary>The messages whose senders are told now that they wait, by sender: once for each message, together for one sender.</summary>
    /// <param name="waiting">What waits for one thread.</param>
    /// <param name="reason">What holds it; null when nothing does, or the thread is only at work.</param>
    /// <param name="runs">Whether a thread runs: a sender that has ended is told when it runs again, if the message still waits then.</param>
    public static List<(string Sender, List<PendingRun> Messages)> NoticesDue(IReadOnlyList<PendingRun> waiting, WaitReason? reason, DateTimeOffset now, Func<string, bool> runs)
    {
        foreach (var run in waiting) run.HeldSince = reason is null ? null : run.HeldSince ?? now;
        return reason is null ? [] : [.. waiting.Where(r => !r.Told && r.Sender is { } sender && runs(sender)).GroupBy(r => r.Sender!)
            .Where(g => g.Any(r => now - r.HeldSince >= NoticeAfter)).Select(g => (g.Key, g.OrderBy(r => r.Order).ToList()))];
    }

    public static string Notice(IReadOnlyList<PendingRun> messages, WaitReason reason, DateTimeOffset now)
    {
        var one = messages.Count == 1;
        return $"[Reframe: at {Clock(now)} your {(one ? "message" : $"{messages.Count} messages")} to \"{messages[0].Task.Name}\" (thread ID {messages[0].Task.TargetThreadId}; sent {string.Join(", ", messages.Select(m => Clock(m.Order)))}) "
            + $"still {(one ? "waits" : "wait")}: {reason.Why}. {reason.Next} You need not answer this.]";
    }

    static string Clock(DateTimeOffset at) => at.LocalDateTime.ToString("HH:mm", System.Globalization.CultureInfo.InvariantCulture);
}

/// <summary>Which screens of which threads the log has already. Two that differ only in their numbers and signs (a clock, a share) are one.</summary>
public sealed partial class ScreenLog
{
    readonly HashSet<(string, string)> told = [];

    [GeneratedRegex(@"[^\p{L}]+")] private static partial Regex NoLetters();

    public bool IsNew(string sessionId, IReadOnlyList<string> rows) => told.Add((sessionId, NoLetters().Replace(string.Join(' ', rows), " ")));
}
