using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Threads' goals (<see cref="ThreadGoals"/>): open_thread's goal and the set_goal tool. A running thread is
/// given its goal with its client's own /goal once it can take it (<see cref="ThreadGoals.CanTake"/>); one not running,
/// at its next start.</summary>
sealed partial class ShellController
{
    readonly HashSet<string> goaling = [];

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
        var matches = ThreadsNamed(askerId, name);
        if (matches.Count == 0) return "not set: no other thread has that name (a thread does not set or clear its own goal)";
        if (matches.Count > 1) return "not set: more than one thread has that name; name the one you mean with its id in brackets: " + Candidates(matches);
        var target = matches[0];
        if (!ThreadGoals.MaySet(askerId, target, State.Preferences.ManagerThread, State.Sessions)) return "not set: only the thread it is listed under (its opener unless the user moved it) or the manager thread sets its goal";
        SetGoalOf(target, goal);
        var when = Runs(target.Id) ? "now" : "when it next starts";
        return goal is null ? $"goal cleared ({(target.Launch.Provider == "gemini" ? "it is asked to cancel its /goal" : "/goal clear")} {when})" : $"goal set: it is given /goal {when}";
    }

    void SetGoalOf(SessionRecord record, string? goal)
    {
        record.Goal = goal;
        Save();
        SyncGoals();
    }

    /// <summary>Gives each running thread whose goal changed its /goal (or what clears it), once it can take it.</summary>
    internal void SyncGoals()
    {
        if (Quitting || !Writable || KeptPending) return;
        foreach (var record in State.Sessions.Values.ToList())
            // A paused thread's goal waits too: /goal can send it back to work.
            // A ChatGPT thread's waits for the proxy, as its messages do (a /goal typed in then fails and counts as given).
            if (ThreadGoals.ToType(record) is { } text && !goaling.Contains(record.Id) && Runs(record.Id) && record.PausedAt is null
                && !SignInBlocks(record)
                && ThreadGoals.CanTake(record, StatusOf(record.Id), firstPrompts.ContainsKey(record.Id)))
                _ = GiveGoalAsync(record, text);
    }

    async Task GiveGoalAsync(SessionRecord record, string text)
    {
        goaling.Add(record.Id);
        var goal = record.Goal;
        try
        {
            var typed = await TypeInAsync(record.Id, text, ready: () => !KeptPending);
            // A command that has to wait is kept nowhere; a plain text (what ends a Gemini thread's goal) is in the queue by now.
            if (typed == Typed.No || typed == Typed.Held && new SentText(text).IsCommand) return;
            record.GoalSent = goal;
            SaveSoon();
            System.Diagnostics.Trace.WriteLine($"goal: {record.Id} given {(goal is null ? "the end of its goal" : "its /goal")}");
        }
        finally
        {
            goaling.Remove(record.Id);
        }
    }
}
