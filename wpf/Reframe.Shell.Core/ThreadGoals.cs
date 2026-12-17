namespace Reframe.Shell.Core;

/// <summary>A thread's goal (open_thread's goal, set_goal): the condition that must hold before it may stop. Both
/// clients have their own /goal, and the thread is given it there: Claude Code's checks the condition at each stop
/// and sends the thread back to work until it holds (it keeps the goal across a resume; only /goal clear ends it);
/// agy's keeps the thread working until its model marks the goal complete, and cancels it when asked to.</summary>
public static class ThreadGoals
{
    /// <summary>Claude Code's /goal takes at most this many characters.</summary>
    public const int MaxLength = 4000;

    /// <summary>The condition as one line (what is typed after /goal must not hold an Enter), or null for none.</summary>
    public static string? Normalize(string? goal)
    {
        if (goal is null) return null;
        var line = string.Join(' ', goal.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries));
        if (line.Length == 0) return null;
        return line.Length > MaxLength ? line[..MaxLength] : line;
    }

    /// <summary>agy has no "/goal clear": its goal ends when the user asks it to cancel the goal.</summary>
    public const string CancelGemini = "[Reframe: the thread that opened you cancelled your /goal. Stop working toward that goal now; cancel it.]";

    /// <summary>What to type into the thread for its goal to match the record's: "/goal ...", or what clears it; null
    /// when it already matches.</summary>
    public static string? ToType(SessionRecord record)
    {
        if (record.Goal == record.GoalSent) return null;
        if (record.Goal is { } goal) return "/goal " + goal;
        return record.Launch.Provider == "gemini" ? CancelGemini : "/goal clear";
    }

    /// <summary>Whether the thread can take its /goal now: a running Claude Code idle or busy (/goal runs at once, and
    /// starts a turn toward the goal when the thread was idle); agy only idle, once its first prompt is in (a slash
    /// command typed into a busy agy is not taken at once, and the starting turn has no task yet).</summary>
    public static bool CanTake(SessionRecord record, string status, bool firstPromptPending) =>
        record.Launch.Provider == "gemini" ? status == "idle" && !firstPromptPending : status is "idle" or "busy";

    /// <summary>Whether <paramref name="askerId"/> may set the goal of <paramref name="target"/>: the thread that opened
    /// it, or the manager thread. A thread does not clear its own: its client's goal check decides.</summary>
    public static bool MaySet(string askerId, SessionRecord target, string? managerThread) =>
        target.OpenedBy == askerId || managerThread == askerId;

    /// <summary>request_audit's change of an auditor's model or effort: also an auditor the owner opened (no opener),
    /// which a project's manager may not otherwise change. Only threads named "... Auditor".</summary>
    public static bool MaySetAuditor(string askerId, SessionRecord target, string? managerThread) =>
        MaySet(askerId, target, managerThread)
        || string.IsNullOrEmpty(target.OpenedBy) && StateValues.SessionLabel(target.Name, target.ClaudeName, target.Cwd).Replace(" ", "").EndsWith("Auditor", StringComparison.OrdinalIgnoreCase);
}
