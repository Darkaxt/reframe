using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>A Gemini thread's turn that ended in an error (agy's Stop hook with an error, such as a model call Google's
/// server refused with 404): agy then waits at its prompt, and nothing tells whoever waits for the thread. The first such
/// error has the thread go on; a second in a row (no clean Stop between) goes to the thread that opened it.</summary>
public sealed partial class GeminiTurnErrors
{
    readonly Dictionary<string, int> streak = new(StringComparer.Ordinal);
    readonly Dictionary<string, DateTimeOffset> limits = new(StringComparer.Ordinal);
    /// <summary>The limits the host keeps too: over when it says so.</summary>
    readonly HashSet<string> kept = new(StringComparer.Ordinal);
    /// <summary>The provider's clock and ours differ.</summary>
    static readonly TimeSpan Margin = TimeSpan.FromMinutes(1);

    /// <summary>The threads whose refusal was answered: it is told once for each reset.</summary>
    readonly HashSet<string> told = new(StringComparer.Ordinal);

    /// <summary>Wait: refused for the provider's limit, which resets at <see cref="LimitedUntil"/>. Again: refused for one that was told; it
    /// still has to go on once. NoTime: refused so, without a time. SignIn: refused for a lost sign-in (never retried).</summary>
    public enum Action { None, Retry, Report, Wait, Again, NoTime, SignIn }

    [GeneratedRegex(@"\bquota reached\b|\bquota limit\b|\bupgrade your subscription\b", RegexOptions.IgnoreCase)] private static partial Regex Limit();
    [GeneratedRegex(@"\bresets? in (?=\d)(?:(\d+)d)?\s*(?:(\d+)h)?\s*(?:(\d+)m(?!s))?\s*(?:(\d+)(?:\.\d+)?s)?", RegexOptions.IgnoreCase)] private static partial Regex ResetsIn();

    /// <summary>What to do after the thread's Stop: <paramref name="error"/> is null or empty for a turn that ended well. A refusal for
    /// the limit is answered once for each reset: going on at once would only be refused again.</summary>
    public Action Stopped(string sessionId, string? error, DateTimeOffset now)
    {
        if (string.IsNullOrWhiteSpace(error))
        {
            streak.Remove(sessionId);
            Forget(sessionId);
            return Action.None;
        }
        if (TurnFailure.IsSignInError(error))
        {
            streak.Remove(sessionId);
            return Action.SignIn;
        }
        if (Limit().IsMatch(error))
        {
            if (ResetsIn().Match(error) is not { Success: true } match)
                return (streak[sessionId] = Math.Max(2, streak.GetValueOrDefault(sessionId) + 1)) == 2 ? Action.NoTime : Action.None;
            streak.Remove(sessionId);
            int Part(int n) => int.TryParse(match.Groups[n].Value, out var value) ? value : 0;
            // Until the host tells its time (HostSays), and for a thread in a host from before it kept one.
            var until = now + new TimeSpan(Part(1), Part(2), Part(3), Part(4)) + Margin;
            var known = limits.TryGetValue(sessionId, out var last) && (until - last).Duration() < TimeSpan.FromMinutes(5);
            limits[sessionId] = until;
            // The host may not have written this one down yet.
            kept.Remove(sessionId);
            seen.Remove(sessionId);
            return !told.Add(sessionId) && known ? Action.Again : Action.Wait;
        }
        var count = streak[sessionId] = streak.GetValueOrDefault(sessionId) + 1;
        return count switch { 1 => Action.Retry, 2 => Action.Report, _ => Action.None };
    }

    /// <summary>When the thread's provider takes requests again; null when it does now, as far as is known.</summary>
    public DateTimeOffset? LimitedUntil(string sessionId, DateTimeOffset now) => LimitOf(sessionId) is { } until && until > now ? until : null;

    /// <summary>When the thread's limit resets or did, until it goes on; null without one.</summary>
    public DateTimeOffset? LimitOf(string sessionId)
    {
        var onScreen = seen.TryGetValue(sessionId, out var menu) ? menu.Until : (DateTimeOffset?)null;
        return limits.TryGetValue(sessionId, out var until) && !(onScreen > until) ? until : onScreen;
    }

    /// <summary>What the host keeps of the provider's refusal (<see cref="Quota.RefusalOf"/>): its time counts, and once it no longer
    /// holds (a reset credit can end it early) the thread goes on. One it never kept is left as it is.</summary>
    public void HostSays(string sessionId, Quota.Refusal refusal)
    {
        if (refusal is { Holds: true, Until: { } until })
        {
            limits[sessionId] = DateTimeOffset.FromUnixTimeMilliseconds((long)until) + Margin;
            kept.Add(sessionId);
            seen.Remove(sessionId);
        }
        else if (!refusal.Holds && kept.Contains(sessionId)) Forget(sessionId);
    }

    public void Forget(string sessionId)
    {
        limits.Remove(sessionId);
        kept.Remove(sessionId);
        seen.Remove(sessionId);
        told.Remove(sessionId);
    }

    /// <summary>A limit known from before a restart.</summary>
    public void Restore(string sessionId, DateTimeOffset until)
    {
        if (!limits.TryGetValue(sessionId, out var known) || known < until) limits[sessionId] = until;
    }

    static string Short(string error) => error.Length > 400 ? error[..400] + "…" : error;

    public static string Retry(string error) =>
        $"[Reframe: your last turn ended in an error from the model's server ({Short(error)}). Nothing was lost: continue the task from where it stopped.]";

    public static string Report(string threadName, string error) =>
        $"[Reframe: the Gemini thread \"{threadName}\" you opened stopped twice in a row on an error from the model's server ({Short(error)}); "
        + "Reframe had it continue once already. It waits at its prompt and will not report on its own. Tell it to go on with message_thread, "
        + "give the work to another thread, or close it.]";

    /// <summary>For the refused thread, once its limit has reset.</summary>
    public const string GoOn = "[Reframe: your last turn was refused because the provider's usage limit was reached. It takes requests again. Nothing was lost: continue the task from where it stopped.]";

    public static string Waits(string threadName, DateTimeOffset until) =>
        $"[Reframe: the Gemini thread \"{threadName}\" you opened reached its provider's usage limit, which resets at {until.ToLocalTime().ToString("ddd HH:mm", System.Globalization.CultureInfo.InvariantCulture)}. "
        + "Reframe has it go on by itself then, and messages for it wait until then: there is nothing to do. If its work cannot wait, give it to another thread.]";

    public static string NoTime(string threadName, string error) =>
        $"[Reframe: the Gemini thread \"{threadName}\" you opened was refused because its provider's usage limit is reached ({Short(error)}). When it resets was not told, so Reframe does not have it go on. "
        + "Tell it to go on with message_thread later, or give the work to another thread.]";
}
