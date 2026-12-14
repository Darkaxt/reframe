using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Threads' goals (<see cref="ThreadGoals"/>): open_thread's goal and the set_goal tool. A running Claude or GPT
/// thread is given its goal with /goal as soon as its Claude Code takes input (idle or busy: /goal runs at once, and
/// starts a turn toward the goal when the thread was idle); one not running gets it at its next start. A Gemini thread
/// is sent back to work at each clean stop while its goal is set.</summary>
sealed partial class ShellController
{
    readonly HashSet<string> goaling = [];
    /// <summary>Gemini thread id → how many times it was sent back to work for its current goal.</summary>
    readonly Dictionary<string, int> goalNudges = [];

    async Task SetGoalAsync(JsonObject hook)
    {
        var askerId = (string?)hook["sessionId"];
        string? Text(string key) => hook["payload"] is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) ? s : null;
        if (askerId is null || !State.Sessions.ContainsKey(askerId) || Text("setGoal")?.Trim() is not { Length: > 0 } name) return;
        var outcome = SetGoal(askerId, name, ThreadGoals.Normalize(Text("goal")));
        TaskLog($"goal: {askerId}: \"{name}\": {outcome}");
        if (Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: set_goal \"{name}\": {outcome}]");
    }

    string SetGoal(string askerId, string name, string? goal)
    {
        if (!Writable) return "not set: Reframe is watching read-only";
        var self = State.Sessions[askerId];
        var matches = string.Equals(name, StateValues.SessionLabel(self.Name, self.ClaudeName, self.Cwd), StringComparison.Ordinal) || name == askerId
            ? new List<SessionRecord> { self } : ThreadsNamed(askerId, name);
        if (matches.Count == 0) return "not set: no thread has that name";
        if (matches.Count > 1) return "not set: more than one thread has that name; name the one you mean with its id in brackets: " + string.Join(", ", matches.Select(r => $"[{r.Id[..6]}] ({r.Lifecycle})"));
        var target = matches[0];
        if (!ThreadGoals.MaySet(askerId, target, goal, State.Preferences.ManagerThread))
            return target.Id == askerId ? (target.Launch.Provider == "gemini" ? "not set: a thread may only clear its own goal; the thread that opened it sets it" : "not set: Claude Code's /goal check decides when your goal holds; if you are truly blocked, pause it with your pause_goal tool and report") : "not set: only the thread that opened it (or the manager thread) sets its goal";
        SetGoalOf(target, goal);
        return goal is null ? "goal cleared" : target.Launch.Provider == "gemini"
            ? "goal set: Reframe sends it back to work at each stop until the goal is cleared"
            : Runs(target.Id) ? "goal set: it is given /goal now" : "goal set: it is given /goal when it next starts";
    }

    void SetGoalOf(SessionRecord record, string? goal)
    {
        record.Goal = goal;
        goalNudges.Remove(record.Id);
        Save();
        SyncGoals();
    }

    /// <summary>Gives each running Claude Code whose goal changed its /goal (or /goal clear), once it takes input.</summary>
    void SyncGoals()
    {
        if (Quitting || !Writable) return;
        foreach (var record in State.Sessions.Values.ToList())
            if (ThreadGoals.ToType(record) is { } text && !goaling.Contains(record.Id) && Runs(record.Id) && StatusOf(record.Id) is "idle" or "busy")
                _ = GiveGoalAsync(record, text);
    }

    async Task GiveGoalAsync(SessionRecord record, string text)
    {
        goaling.Add(record.Id);
        var goal = record.Goal;
        try
        {
            if (!await TypeIntoAsync(record.Id, text)) return;
            record.GoalSent = goal;
            SaveSoon();
            System.Diagnostics.Trace.WriteLine($"goal: {record.Id} given {(goal is null ? "/goal clear" : "its /goal")}");
        }
        finally
        {
            goaling.Remove(record.Id);
        }
    }

    /// <summary>A Gemini thread stopped cleanly: with its goal set (and its first prompt given), it goes back to work.</summary>
    void GeminiGoalStopped(SessionRecord record)
    {
        if (record.Goal is not { } goal || firstPrompts.ContainsKey(record.Id)) return;
        var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        var nudges = goalNudges[record.Id] = goalNudges.GetValueOrDefault(record.Id) + 1;
        if (nudges > ThreadGoals.MaxNudges)
        {
            SetGoalOf(record, null);
            System.Diagnostics.Trace.WriteLine($"goal: {record.Id} stopped {ThreadGoals.MaxNudges} times with its goal set; cleared");
            if (record.OpenedBy is { Length: > 0 } opener && State.Sessions.ContainsKey(opener) && Runs(opener))
                _ = TypeIntoAsync(opener, ThreadGoals.GaveUp(name, goal));
            return;
        }
        System.Diagnostics.Trace.WriteLine($"goal: {record.Id} stopped with its goal set; sent back to work ({nudges})");
        _ = TypeIntoAsync(record.Id, ThreadGoals.Nudge(goal, name));
    }
}
