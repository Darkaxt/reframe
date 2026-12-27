using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The set_thread_model tool (<see cref="ThreadModelChange"/>): another thread's model or effort, changed after
/// it was opened. The record takes it at once (the next start keeps it); a running Claude Code thread is given /model
/// and /effort once it is idle, and a running Gemini thread is restarted on agy's new id once nothing keeps that from
/// going unnoticed (<see cref="ClientMoveWaitsFor"/>), its conversation resumed. Until the change has reached the
/// client, a turn that ended on the old model or effort does not take the record back (<see cref="ThreadModelChange.Stale"/>).</summary>
sealed partial class ShellController
{
    sealed record ModelChange(string AskerId, string Name, string? Model, string? Effort, string? OldModel, string? OldEffort)
    {
        public bool Applied { get; set; }
        /// <summary>A turn since showed the model, the effort: each is looked for on its own.</summary>
        public bool ModelSeen { get; set; }
        public bool EffortSeen { get; set; }
        /// <summary>A Gemini thread runs on it: its restart is what shows that.</summary>
        public bool Reached { get; set; }
        /// <summary>Why the restart it needs did not work, and the client that ran then (0: none): the next one starts with it.</summary>
        public string? Failed { get; set; }
        public int FailedPid { get; set; }
    }

    readonly Dictionary<string, ModelChange> modelChanges = [];
    readonly HashSet<string> modelChanging = [];

    async Task SetThreadModelAsync(JsonObject hook)
    {
        var askerId = (string?)hook["sessionId"];
        string? Text(string key) => hook["payload"] is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) ? s : null;
        if (askerId is null || !State.Sessions.ContainsKey(askerId) || Text("setModel")?.Trim() is not { Length: > 0 } name) return;
        var outcome = SetThreadModel(askerId, name, Text("model"), Text("effort"));
        TaskLog($"model: {askerId}: \"{name}\": {outcome}");
        if (Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: set_thread_model \"{name}\": {outcome}]");
    }

    string SetThreadModel(string askerId, string name, string? model, string? effort)
    {
        if (!Writable) return "not changed: Reframe is watching read-only";
        var matches = ThreadsNamed(askerId, name);
        if (matches.Count == 0) return "not changed: no other thread has that name (a thread does not change its own model)";
        if (matches.Count > 1) return "not changed: more than one thread has that name; name the one you mean with its id in brackets: " + string.Join(", ", matches.Select(r => $"[{r.Id[..6]}] ({r.Lifecycle})"));
        var target = matches[0];
        if (!ThreadGoals.MaySet(askerId, target, State.Preferences.ManagerThread, State.Sessions)) return "not changed: only the thread it is listed under (its opener unless the user moved it) or the manager thread changes its model";
        var (newModel, newEffort, refusal) = ThreadModelChange.Check(target.Launch.Provider ?? "chatgpt", model, effort, ModelCatalog.Current);
        return refusal is not null ? "not changed: " + refusal : ChangeModel(target, askerId, name, newModel, newEffort);
    }

    /// <summary>Gives the thread another model or effort, checked before: the record at once, its running client once idle.</summary>
    /// <param name="askerId">The thread to tell when it reached the client; "" for the user, who sees it in the tile.</param>
    string ChangeModel(SessionRecord target, string askerId, string name, string? newModel, string? newEffort)
    {
        var gemini = target.Launch.Provider == "gemini";
        // The family can lack the effort the thread had: the two change together.
        if (gemini && ThreadModelChange.GeminiEffort(newModel ?? target.Launch.Model, newEffort ?? target.Launch.Effort) is { } has && has != (newEffort ?? target.Launch.Effort)) newEffort = has;
        // An earlier change its client was not told of yet goes along: a model and then an effort are both given.
        var before = modelChanges.GetValueOrDefault(target.Id) is { Applied: false } waiting ? waiting : null;
        var change = new ModelChange(askerId, name, newModel ?? before?.Model, newEffort ?? before?.Effort,
            before?.OldModel ?? seenModels.GetValueOrDefault(target.Id) ?? target.Launch.Model, before?.OldEffort ?? seenEfforts.GetValueOrDefault(target.Id) ?? target.Launch.Effort);
        if (newModel is not null)
        {
            target.Launch.Model = newModel;
            NewSession.StopFollowing(target.Launch, "model");
            movedByDefaults.Remove(target.Id);
        }
        if (newEffort is not null)
        {
            target.Launch.Effort = newEffort;
            NewSession.StopFollowing(target.Launch, "effort");
            effortMovedByDefaults.Remove(target.Id);
        }
        Save();
        HeaderChanged(target.Id);
        var what = string.Join(", ", new[] { newModel, newEffort is null ? null : newEffort + " effort" }.OfType<string>());
        if (!Runs(target.Id))
        {
            modelChanges.Remove(target.Id);
            return $"set to {what}: it starts with it next time";
        }
        modelChanges[target.Id] = change;
        SyncModelChanges();
        return gemini ? $"set to {what}: it is restarted on it once idle (its conversation resumes); a message tells you when"
            : $"set to {what}: it is given {string.Join(" and ", ThreadModelChange.Commands(newModel, newEffort).Select(c => c.Split(' ')[0]))} once idle; a message tells you when";
    }

    /// <summary>Applies each waiting change whose thread can take it now; drops those whose thread no longer runs (its
    /// next start takes the record's model).</summary>
    void SyncModelChanges()
    {
        if (Quitting || !Writable) return;
        var now = DateTimeOffset.Now;
        foreach (var (id, change) in modelChanges.ToList())
        {
            if (change.Failed is not null && State.Sessions.ContainsKey(id))
            {
                if (HostSessions.TryGetValue(id, out var hosted) && hosted.Pid > 0 && hosted.Pid != change.FailedPid) modelChanges.Remove(id);
                continue;
            }
            if (!State.Sessions.TryGetValue(id, out var record) || !Runs(id) && !clientMoving.Contains(id))
            {
                modelChanges.Remove(id);
                continue;
            }
            if (change.Applied || modelChanging.Contains(id) || clientMoving.Contains(id)) continue;
            if (record.Launch.Provider == "gemini")
            {
                if (ClientMoveWaitsFor(id, record, now) is null) _ = RestartOnModelAsync(id, record, change);
            }
            else if (StatusOf(id) is "idle" or "background" && !startsPending.Contains(id) && !AwaitsFirstPrompt(id))
                _ = TypeModelAsync(id, change);
        }
    }

    async Task TypeModelAsync(string id, ModelChange change)
    {
        modelChanging.Add(id);
        try
        {
            foreach (var command in ThreadModelChange.Commands(change.Model, change.Effort))
                if (!await TypeIntoAsync(id, command)) return;
            change.Applied = true;
            System.Diagnostics.Trace.WriteLine($"models: {id} given {string.Join(" and ", ThreadModelChange.Commands(change.Model, change.Effort))}");
            await ReportModelChangeAsync(change, "applied: its client took " + string.Join(" and ", ThreadModelChange.Commands(change.Model, change.Effort)));
        }
        finally
        {
            modelChanging.Remove(id);
        }
    }

    async Task RestartOnModelAsync(string id, SessionRecord record, ModelChange change)
    {
        modelChanging.Add(id);
        try
        {
            var onto = record.Launch.Model is { } family ? ModelNames.AgyModel(family, record.Launch.Effort) : "its default model";
            System.Diagnostics.Trace.WriteLine($"models: restarting {id} on {onto}");
            var started = await RestartAsync(id, "models", onto);
            if (started) change.Applied = change.Reached = true;
            else (change.Failed, change.FailedPid) = ("its restart failed", HostSessions.GetValueOrDefault(id)?.Pid ?? 0);
            await ReportModelChangeAsync(change, started ? $"applied: it was restarted on {onto} and resumed its conversation"
                : $"its client was ended but did not start again on {onto} ({startErrors.GetValueOrDefault(id) ?? "unknown"}); it takes the model when it next starts");
        }
        finally
        {
            modelChanging.Remove(id);
        }
    }

    async Task ReportModelChangeAsync(ModelChange change, string outcome)
    {
        TaskLog($"model: {change.AskerId}: \"{change.Name}\": {outcome}");
        if (Runs(change.AskerId)) await TypeIntoAsync(change.AskerId, $"[Reframe: set_thread_model \"{change.Name}\": {outcome}]");
    }

    /// <summary>Whether the model or effort a finished turn showed is the one from before a change that has not reached
    /// the client yet (not to be synced back into the record). Once turns showed all it changed (or another the user typed)
    /// the watch ends.</summary>
    (bool Model, bool Effort) StaleAfterChange(string id, string? model, string? effort)
    {
        if (!modelChanges.TryGetValue(id, out var change)) return (false, false);
        var staleModel = model is not null && ThreadModelChange.Stale(change.OldModel, change.Model, model);
        var staleEffort = effort is not null && ThreadModelChange.StaleEffort(change.OldEffort, change.Effort, effort);
        if (change.Applied && (model is not null || effort is not null))
        {
            change.ModelSeen |= model is not null && !staleModel;
            change.EffortSeen |= effort is not null && !staleEffort;
            var told = seenEfforts.ContainsKey(id) || ModelInUseOf(id)?.Effort is not null;
            if (ThreadModelChange.Settled(change.Model, change.Effort, change.ModelSeen, change.EffortSeen, told)) modelChanges.Remove(id);
        }
        return (staleModel, staleEffort);
    }
}
