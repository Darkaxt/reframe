namespace Reframe.Shell.Core;

/// <summary>
/// The top bar's messages to running threads (Pause, Continue, Clean up, and one of the user's own): which threads
/// each goes to and what it says. A thread waiting on a question (a permission prompt would take the text as its
/// answer) or still starting is never typed into. A thread that is busy gets Ctrl+B first, so that a long command it
/// runs goes to the background and the message is read at the next turn instead of after the command.
/// </summary>
public static class Broadcast
{
    public const string Pause = "pause", Continue = "continue", Cleanup = "cleanup", Custom = "custom";

    /// <summary>Ctrl+B: Claude Code moves the command it runs to the background.</summary>
    public const string Background = "\u0002";

    public const string PauseText =
        "[Reframe] Please reach a safe pause point now: finish or stop the current step, save your work (commit it or " +
        "note where you are), and stop any command or task that would take more than 5 minutes; a command that was just " +
        "moved to the background counts too. Then say where you stopped and wait for a message to continue.";

    public const string ContinueText =
        "[Reframe] You can continue now: pick up where you paused, re-check anything that may have changed while you " +
        "waited, and go on with your plan.";

    public const string CleanupText =
        "[Reframe] Priority change before you continue: look for old or superseded files your project owns (temporary " +
        "outputs, stale builds, replaced copies, leftovers of earlier attempts) and delete them, following this machine's " +
        "cleanup rules. If a deletion needs elevated rights, ask me with an input request instead of skipping it. When " +
        "done, list what you removed, then go back to the plan or issue you were working on.";

    public static string? TextOf(string kind) => kind switch
    {
        Pause => PauseText,
        Continue => ContinueText,
        Cleanup => CleanupText,
        _ => null,
    };

    /// <summary>A thread the message is for, whether it gets Ctrl+B first, and whether nothing is typed into it (Quiet):
    /// Pause only marks a thread that is not at work as paused, and Continue only clears the mark of one that has ended.</summary>
    public readonly record struct Target(string SessionId, bool Interrupt, bool Quiet = false);

    /// <summary>The threads among <paramref name="sessions"/> the message is for (<paramref name="statusOf"/> says
    /// "ended" for one that does not run). Pause: every running thread; those at work (busy, or with a command in the
    /// background) are asked to pause, the others only marked paused (Quiet), unless they already are. While a thread is
    /// paused, the messages and runs for it wait. Continue: every paused thread, whatever it is doing; one that has ended
    /// is only unmarked. Clean up and the user's own: every thread that runs and can be typed into.</summary>
    public static List<Target> Targets(string kind, IEnumerable<string> sessions, Func<string, string> statusOf, IReadOnlySet<string> paused)
    {
        var targets = new List<Target>();
        foreach (var id in sessions.Distinct())
        {
            var status = statusOf(id);
            var running = status is not ("ended" or "error");
            Target? target = kind switch
            {
                Pause when status is "busy" or "background" => new Target(id, status == "busy"),
                Pause when running && !paused.Contains(id) => new Target(id, false, Quiet: true),
                Continue when paused.Contains(id) => new Target(id, false, Quiet: !running),
                Pause or Continue => null,
                _ when Takes(status) => new Target(id, status == "busy"),
                _ => null,
            };
            if (target is { } t) targets.Add(t);
        }
        return targets;
    }

    /// <summary>Whether a thread with this status can be typed into: not one that asks something or starts.</summary>
    public static bool Takes(string status) => status is "idle" or "scheduled" or "busy" or "background";

    /// <summary>What became of it: to how many threads it went, and for how many it waits (Pause: how many were only paused,
    /// as nothing is typed into a text of the user's).</summary>
    public static string Result(string kind, int sent, int of, int waits) =>
        $"{kind} sent to {sent} of {of} {(of == 1 ? "thread" : "threads")}" + (waits == 0 ? ""
            : kind == Pause ? $"; {waits} paused without being asked to stop, as {(waits == 1 ? "its prompt is" : "their prompts are")} not free"
            : $"; it waits for {waits} {(waits == 1 ? "thread" : "threads")} until {(waits == 1 ? "its prompt is" : "their prompts are")} free");

    /// <summary>What the confirmation asks, by message and number of threads.</summary>
    public static string Question(string kind, int count)
    {
        var threads = count == 1 ? "1 thread" : $"{count} threads";
        return kind switch
        {
            Pause => $"Pause {threads}? Those at work are asked to reach a safe pause point; messages and task runs for them wait until Continue.",
            Continue => $"Tell {threads} paused to continue? The messages and task runs that waited for them follow.",
            Cleanup => $"Ask {threads} to clean up old files first?",
            _ => $"Send the message to {threads}?",
        };
    }

    /// <summary>Why nothing is sent, by message.</summary>
    public static string NoTarget(string kind) => kind switch
    {
        Pause => "No running thread to pause (those already paused stay paused).",
        Continue => "No thread is paused.",
        _ => "No running thread can take a message right now (threads waiting on a question are left alone).",
    };
}
