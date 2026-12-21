namespace Reframe.Shell.Core;

/// <summary>A thread's model as it runs: a /model typed in its terminal (or the chat chip) changes only the session, so Reframe reads
/// the model its transcript last used and keeps it in the thread's record, where the next start takes it from.</summary>
public static class ModelSync
{
    // Gemini's families stand for agy's ids with an effort (gemini-4-neon for gemini-4-neon-high).
    static readonly string[] Families = ["fable", "opus", "sonnet", "haiku", .. ModelNames.StaticGemini];

    /// <summary>The models a Claude thread's tier aliases stand for now (spawn_plan/providers.rs CLAUDE_TIERS names the first
    /// two for the client): a session seen on one keeps the alias, so it follows the next model of its tier and keeps the
    /// [1m] window the alias gives, instead of a bare id the client does not know.</summary>
    static readonly Dictionary<string, string> TierOf = new(StringComparer.OrdinalIgnoreCase)
    {
        ["claude-opus-5-6"] = "opus", ["claude-sonnet-5-6"] = "sonnet", ["claude-haiku-5-5"] = "haiku",
    };

    /// <summary>The model to store when a session ran <paramref name="seen"/> while its record says <paramref name="stored"/>; null
    /// when they are the same model (an alias such as "opus" stands for any version of it, and a "[1m]" suffix is ignored) or
    /// nothing usable was seen. A record without a model takes the one seen.</summary>
    public static string? Changed(string? stored, string? seen)
    {
        if (string.IsNullOrWhiteSpace(seen) || seen.StartsWith('<')) return null;
        seen = seen.Trim();
        if (TierOf.TryGetValue(seen.Split('[')[0], out var tier)) seen = tier;
        var plain = (stored ?? "").Trim();
        var bracket = plain.IndexOf('[');
        if (bracket > 0) plain = plain[..bracket];
        if (TierOf.TryGetValue(plain, out var storedTier)) plain = storedTier;
        if (plain.Length == 0 || plain.Equals("default", StringComparison.OrdinalIgnoreCase)) return seen;
        if (Families.Contains(plain, StringComparer.OrdinalIgnoreCase) || ModelNames.Gemini.Contains(plain, StringComparer.OrdinalIgnoreCase))
            return seen.Contains(plain, StringComparison.OrdinalIgnoreCase) ? null : seen;
        return plain.Equals(seen, StringComparison.OrdinalIgnoreCase) ? null : seen;
    }
}

/// <summary>The reasoning effort a thread runs with, kept as its model is: an /effort typed in it (or the chat's choice)
/// becomes the record's, so the header, the chat view and the next start keep it instead of the launch choice.</summary>
public static class EffortSync
{
    /// <summary>The effort to store when the session's last turn ran with <paramref name="seen"/>, or null. <paramref
    /// name="previous"/> is what its turn before showed (null right after the shell started): a change between the two is
    /// one the user made. Without it, an effort other than the record's counts only when the record names one the
    /// defaults did not just move (that one waits for the next start).</summary>
    public static string? Changed(string? stored, string? previous, string? seen, bool movedByDefaults)
    {
        if (seen is null || !NewSession.EffortLevels.Contains(seen) || seen == stored) return null;
        if (previous is not null) return previous != seen ? seen : null;
        return stored is not null && !movedByDefaults ? seen : null;
    }
}

/// <summary>When a thread's turn ended, so its transcript is read for the model and effort it ran with: at "done", and
/// also when it stops with background work still running (a thread that always leaves a shell or a monitor running never
/// gets "done", and its /model or /effort would never reach its record or its header).</summary>
public static class TurnEnd
{
    public static bool Ended(SessionStatus? before, SessionStatus now) =>
        now.Notify == "done" || (now.Status == "background" && before?.Status != "background");
}
