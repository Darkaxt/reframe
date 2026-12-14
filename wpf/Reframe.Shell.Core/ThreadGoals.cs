namespace Reframe.Shell.Core;

/// <summary>A thread's goal (open_thread's goal, set_goal): the condition that must hold before it may stop. A Claude or
/// GPT thread is given it as Claude Code's own /goal (a check at each stop sends it back to work until the condition
/// holds; Claude Code keeps it across a resume). agy has no /goal: a Gemini thread is sent back to work by Reframe at
/// each clean stop (<see cref="Nudge"/>) until the goal is cleared, at most <see cref="MaxNudges"/> times for one goal.</summary>
public static class ThreadGoals
{
    /// <summary>Claude Code's /goal takes at most this many characters.</summary>
    public const int MaxLength = 4000;

    /// <summary>How many times a Gemini thread is sent back to work for one goal before Reframe gives up and tells its opener.</summary>
    public const int MaxNudges = 30;

    /// <summary>The condition as one line (what is typed after /goal must not hold an Enter), or null for none.</summary>
    public static string? Normalize(string? goal)
    {
        if (goal is null) return null;
        var line = string.Join(' ', goal.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        if (line.Length == 0) return null;
        return line.Length > MaxLength ? line[..MaxLength] : line;
    }

    /// <summary>What to type into a running Claude Code for its goal to match the record's: "/goal ..." or "/goal clear";
    /// null when it already does, or for a Gemini thread.</summary>
    public static string? ToType(SessionRecord record)
    {
        if (record.Launch.Provider == "gemini" || record.Goal == record.GoalSent) return null;
        return record.Goal is null ? "/goal clear" : "/goal " + record.Goal;
    }

    /// <summary>Whether <paramref name="askerId"/> may set <paramref name="goal"/> on <paramref name="target"/>: the thread
    /// that opened it, the manager thread, or a Gemini thread clearing its own once it holds (Reframe's nudges have no
    /// check of their own). A Claude or GPT thread does not clear its own /goal: Claude Code's check decides, and it can
    /// pause the goal when truly blocked.</summary>
    public static bool MaySet(string askerId, SessionRecord target, string? goal, string? managerThread) =>
        target.OpenedBy == askerId || managerThread == askerId || (target.Id == askerId && goal is null && target.Launch.Provider == "gemini");

    /// <summary>Typed into a Gemini thread that stopped with its goal set.</summary>
    public static string Nudge(string goal, string threadName) =>
        $"[Reframe: your goal is still set: \"{goal}\". Keep working toward it now, without asking. Once it genuinely holds "
        + $"(check the real state), clear it with set_goal (name \"{threadName}\", goal \"\") and send your report. If you are "
        + "blocked on something only another thread or the user can fix, send that report with message_thread and clear the goal.]";

    /// <summary>Told to the opener when a Gemini thread kept stopping with its goal set.</summary>
    public static string GaveUp(string threadName, string goal) =>
        $"[Reframe: the Gemini thread \"{threadName}\" stopped {MaxNudges} times with its goal set (\"{goal}\"); Reframe sent "
        + "it back to work each time and has now cleared the goal. Check its work with read_thread, then set the goal again with set_goal, "
        + "message it, or take the task over.]";
}
