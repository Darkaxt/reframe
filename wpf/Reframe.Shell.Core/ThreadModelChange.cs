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

    /// <summary>What is typed into a running Claude Code thread for the change: /model, then /effort.</summary>
    public static IReadOnlyList<string> Commands(string? model, string? effort) =>
        [.. new[] { model is null ? null : "/model " + model, effort is null ? null : "/effort " + effort }.OfType<string>()];
}
