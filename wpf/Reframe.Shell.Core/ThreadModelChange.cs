namespace Reframe.Shell.Core;

/// <summary>set_thread_model: another thread's model or reasoning effort, changed after it was opened. The record takes
/// it (as a /model or /effort typed in it would, so the next start keeps it); a running Claude Code (Claude, GPT) is
/// given /model and /effort once idle, and a running agy (Gemini, whose effort is part of its model id) is restarted on
/// the new id once idle, its conversation resumed.</summary>
public static class ThreadModelChange
{
    /// <summary>The model and effort to store for a thread on <paramref name="provider"/> (its record's: "anthropic",
    /// "gemini", else ChatGPT), or why not. A Gemini model is stored as its family (gemini-4-neon-xhigh is
    /// gemini-4-neon with the effort xhigh).</summary>
    public static (string? Model, string? Effort, string? Refusal) Check(string? provider, string? model, string? effort, ModelCatalogData? catalog)
    {
        model = string.IsNullOrWhiteSpace(model) ? null : model.Trim();
        effort = string.IsNullOrWhiteSpace(effort) ? null : effort.Trim();
        if (model is null && effort is null) return (null, null, "give a model, a reasoning_effort or both");
        if (effort is not null && !NewSession.EffortLevels.Contains(effort))
            return (null, null, $"{effort} is not an effort: {string.Join(", ", NewSession.EffortLevels)}");
        if (model is null) return (null, effort, null);
        if (provider == "anthropic")
            return ModelNames.Claude.Contains(model, StringComparer.OrdinalIgnoreCase) || model.StartsWith("claude-", StringComparison.OrdinalIgnoreCase)
                ? (model, effort, null)
                : (null, null, $"{model} is not a Claude model: {string.Join(", ", ModelNames.Claude.Skip(1))} or a claude-* id");
        var gemini = provider == "gemini";
        if (ModelCatalog.Refusal(catalog, gemini ? "gemini" : "chatgpt", model) is { } refusal) return (null, null, refusal);
        if (!gemini) return (model, effort, null);
        // agy's id with an effort (gemini-4-neon-xhigh): the family, and that effort unless one was given.
        var family = ModelCatalog.Family(model);
        var carried = model.Length > family.Length + 1 ? model[(family.Length + 1)..] : null;
        return (family, effort ?? (carried is not null && NewSession.EffortLevels.Contains(carried) ? carried : null), null);
    }

    /// <summary>A turn that ended still on the model the thread ran <paramref name="before"/> the change to <paramref
    /// name="wanted"/> (the /model has not gone in yet): the model sync must not take it back into the record. A model
    /// other than both is one the user typed, which counts.</summary>
    public static bool Stale(string? before, string? wanted, string seen) =>
        before is not null && wanted is not null && ModelSync.Changed(wanted, seen) is not null && ModelSync.Changed(before, seen) is null;

    /// <summary><see cref="Stale"/> for the effort.</summary>
    public static bool StaleEffort(string? before, string? wanted, string seen) =>
        before is not null && wanted is not null && seen != wanted && seen == before;

    /// <summary>What finished turns showed since a change was asked for: which of it is still from before the change, and whether each
    /// thing it changed was shown.</summary>
    public sealed class Evidence(string? oldModel, string? oldEffort, string? model, string? effort)
    {
        bool modelSeen, effortSeen, effortTold;

        /// <param name="applied">The client was given the change. Before that nothing a turn shows can come from it: with the old value
        /// unknown, the one shown is that.</param>
        /// <param name="told">The client has told an effort before. Of one that never does no turn can show that.</param>
        /// <returns>Whether the model and the effort shown are the ones from before, and whether the change is done with.</returns>
        public (bool Model, bool Effort, bool Done) See(string? seenModel, string? seenEffort, bool applied, bool told)
        {
            if (!applied && oldModel is null && seenModel is not null && model is not null && ModelSync.Changed(model, seenModel) is not null) oldModel = seenModel;
            if (!applied && oldEffort is null && seenEffort is not null && effort is not null && seenEffort != effort) oldEffort = seenEffort;
            var (staleModel, staleEffort) = (seenModel is not null && Stale(oldModel, model, seenModel), seenEffort is not null && StaleEffort(oldEffort, effort, seenEffort));
            effortTold |= told || seenEffort is not null;
            if (!applied || seenModel is null && seenEffort is null) return (staleModel, staleEffort, false);
            modelSeen |= seenModel is not null && !staleModel;
            effortSeen |= seenEffort is not null && !staleEffort;
            return (staleModel, staleEffort, (model is null || modelSeen) && (effort is null || effortSeen || !effortTold));
        }
    }

    /// <summary>The effort a Gemini thread really runs with: agy has a model of its own for each, so one that the family does not
    /// have becomes the nearest it has (Carbon has no xhigh). Any other effort stays as it is.</summary>
    public static string? GeminiEffort(string? model, string? effort)
    {
        if (model is null || effort is null) return effort;
        var family = ModelNames.GeminiFamily(model);
        var id = ModelNames.AgyModel(family, effort);
        return id.Length > family.Length + 1 && id.StartsWith(family + "-", StringComparison.Ordinal) && NewSession.EffortLevels.Contains(id[(family.Length + 1)..])
            ? id[(family.Length + 1)..] : effort;
    }

    /// <summary>What a thread shows of its model: the one in use, the one it changes to until its client shows that, and why that
    /// does not come.</summary>
    public sealed record InWords(string Now, string? Next = null, string? Failed = null)
    {
        public string Text => Next is null ? Now : $"{Now} → {Next}, {Failed ?? "pending"}";
    }

    /// <param name="record">What the thread starts with, the change included.</param>
    /// <param name="live">What the client reported last.</param>
    /// <param name="before">What it ran before a change; null without one.</param>
    /// <param name="given">The client was told of the change.</param>
    public static InWords Show(string? provider, (string? Model, string? Effort) record, ModelInUse? live, (string? Model, string? Effort)? before, bool given, string? failed)
    {
        string Words(string? model, string? effort)
        {
            var name = ModelNames.Label(provider == "gemini" && model is not null ? ModelNames.GeminiFamily(model) : model);
            if (name == "Default") name = "Default model";
            return effort is { Length: > 0 } ? $"{name} · {effort}" : name;
        }
        string Used(ModelInUse used, string? effort) => used.Model + ((used.Effort ?? effort) is { Length: > 0 } e ? " · " + e : "");
        var chosen = Words(record.Model, record.Effort);
        if (before is not { } was) return new(live is { Model: not null } ? Used(live, record.Effort) : chosen);
        // The client shows it already, before a turn ran on it.
        if (given && live is { Model: not null } && ModelSync.Changed(record.Model, live.Model) is null && (record.Effort is null || (live.Effort ?? record.Effort) == record.Effort)
            && (was.Effort == record.Effort || live.Effort == record.Effort)) return new(Used(live, record.Effort));
        return new(live is { Model: not null } ? Used(live, was.Effort) : Words(was.Model, was.Effort), chosen, failed);
    }

    /// <summary>What is typed into a running Claude Code thread for the change: /model, then /effort.</summary>
    public static IReadOnlyList<string> Commands(string? model, string? effort) =>
        [.. new[] { model is null ? null : "/model " + model, effort is null ? null : "/effort " + effort }.OfType<string>()];
}
