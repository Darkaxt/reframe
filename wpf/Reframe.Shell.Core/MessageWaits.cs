using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What was done for a message that waits, once each, also over a restart of Reframe: its sender was told that it waits; its thread's client
/// was started anew; whoever can help was told that the thread needs a look.</summary>
[Flags]
public enum WaitMarks { None = 0, Told = 1, Restarted = 2, NeedsLook = 4 }

/// <summary>Why a message waits, and what happens next.</summary>
public sealed record WaitReason(string Why, string Next);

/// <summary>A thread that was seen at something else than its free prompt.</summary>
/// <param name="Seen">When last.</param>
/// <param name="Screen">What its client shows when that is another screen or one that is not known; null when its prompt is not free, or could not be read.</param>
/// <param name="Since">Since when it is that.</param>
/// <param name="UserTold">The user was told that it needs a look.</param>
public sealed record OffPrompt(DateTimeOffset Seen, string Why, ClientScreen.Stand? Screen, DateTimeOffset Since, bool UserTold = false)
{
    /// <summary>It after one more look.</summary>
    public static OffPrompt After(OffPrompt? before, NotNow no, DateTimeOffset now) =>
        before is { } was && (was.Screen is null) == (no.Screen is null) ? was with { Seen = now, Why = no.Why, Screen = no.Screen } : new(now, no.Why, no.Screen, now);
}

/// <summary>A message that is not typed in: whom that is told and when, and when its thread's client is started anew for it (#1120).</summary>
public static class MessageWaits
{
    /// <summary>How long something holds a message before its sender is told.</summary>
    public static readonly TimeSpan NoticeAfter = TimeSpan.FromMinutes(2);

    /// <summary>How long a message waits because of another screen, and the user did nothing in the thread, before its client is started anew.</summary>
    public static readonly TimeSpan RestartAfter = TimeSpan.FromMinutes(10);

    /// <summary>The messages whose senders are told now that they wait, by sender: once for each message, together for one sender.</summary>
    /// <param name="waiting">What waits for one thread.</param>
    /// <param name="reason">What holds it; null when nothing does, or the thread is only at work.</param>
    /// <param name="runs">Whether a thread runs: a sender that has ended is told when it runs again, if the message still waits then.</param>
    public static List<(string Sender, List<PendingRun> Messages)> NoticesDue(IReadOnlyList<PendingRun> waiting, WaitReason? reason, DateTimeOffset now, Func<string, bool> runs)
    {
        foreach (var run in waiting) run.HeldSince = reason is null ? null : run.HeldSince ?? now;
        return reason is null ? [] : [.. waiting.Where(r => !r.Marks.HasFlag(WaitMarks.Told) && r.Sender is { } sender && runs(sender)).GroupBy(r => r.Sender!)
            .Where(g => g.Any(r => now - r.HeldSince >= NoticeAfter)).Select(g => (g.Key, g.OrderBy(r => r.Order).ToList()))];
    }

    /// <summary>Whether the thread's client is started anew now, once for each message that waits because of its screen. That the thread is idle and nobody
    /// uses it is for the caller to see.</summary>
    /// <param name="holdsText">Its prompt holds a text of the user's.</param>
    /// <param name="lastUser">When the user last typed or sent something there, as far as is known.</param>
    public static bool RestartDue(IEnumerable<PendingRun> waiting, OffPrompt at, bool holdsText, DateTimeOffset? lastUser, DateTimeOffset now) =>
        at.Screen is { } && !holdsText && now - at.Since >= RestartAfter && !(now - lastUser < RestartAfter)
        && waiting.Any(r => !r.Marks.HasFlag(WaitMarks.Restarted) && now - r.WaitingSince >= RestartAfter);

    /// <summary>The messages whose thread was started anew for them and stands at another screen again.</summary>
    public static List<PendingRun> LooksDue(IEnumerable<PendingRun> waiting, OffPrompt at, DateTimeOffset now) =>
        at.Screen is null || now - at.Since < NoticeAfter ? [] : [.. waiting.Where(r => r.Marks.HasFlag(WaitMarks.Restarted) && !r.Marks.HasFlag(WaitMarks.NeedsLook))];

    public static string Notice(IReadOnlyList<PendingRun> messages, WaitReason reason, DateTimeOffset now) =>
        $"[Reframe: at {Clock(now)} {Named(messages)} still {(messages.Count == 1 ? "waits" : "wait")}: {reason.Why}. {reason.Next} You need not answer this or send anything again.]";

    /// <param name="restarted">Its client was started anew, which did not help; else that was not possible.</param>
    public static string LookNotice(IReadOnlyList<PendingRun> messages, bool restarted) =>
        $"[Reframe: the thread \"{messages[0].Task.Name}\" needs a look: {LookWhy(restarted)}. That holds up {Named(messages)}. Reframe goes on trying for up to 12 hours. Look with read_thread; the user can see its terminal. You need not answer this.]";

    public static string LookWhy(bool restarted) =>
        restarted ? "its client was started anew and shows something else than its prompt again" : "its client shows something else than its prompt and could not be started anew";

    static string Named(IReadOnlyList<PendingRun> messages) =>
        $"your {(messages.Count == 1 ? "message" : $"{messages.Count} messages")} to \"{messages[0].Task.Name}\" (sent {string.Join(", ", messages.Select(m => Clock(m.Order)))})";

    static string Clock(DateTimeOffset at) => at.LocalDateTime.ToString("HH:mm", System.Globalization.CultureInfo.InvariantCulture);
}

/// <summary>Which screens of which threads the log has already. Two that differ only in their numbers and signs (a clock, a share) are one.</summary>
public sealed partial class ScreenLog
{
    readonly HashSet<(string, string)> told = [];

    [GeneratedRegex(@"[^\p{L}]+")] private static partial Regex NoLetters();

    public bool IsNew(string sessionId, ClientScreen.Stand screen) => told.Add((sessionId, NoLetters().Replace(string.Join(' ', screen.Lines), " ")));
}
