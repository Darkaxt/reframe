namespace Reframe.Shell.Core;

/// <summary>What waits for a refused thread's limit: Reframe's word to go on, kept over a restart, and how long it is held. Also a limit that
/// only its menu on the screen tells, Claude Code's too (#941).</summary>
public sealed partial class GeminiTurnErrors
{
    /// <summary>When the host was last asked whether a thread's limit still holds.</summary>
    readonly Dictionary<string, DateTimeOffset> looked = new(StringComparer.Ordinal);
    static readonly TimeSpan LookEvery = TimeSpan.FromMinutes(5);

    /// <summary>The limits whose menu was seen on a thread's screen, before or without its client's word of the refusal. UsedUp: its
    /// provider's quota was used up then, as far as Reframe reads it.</summary>
    readonly Dictionary<string, (DateTimeOffset Until, DateTimeOffset At, bool UsedUp)> seen = new(StringComparer.Ordinal);

    /// <summary>How long a limit is taken to hold when neither its menu nor the quota tells: then it is looked at again.</summary>
    static readonly TimeSpan Untold = TimeSpan.FromMinutes(30);

    static List<QuotaWindow> UsedUp(ProviderQuota? quota) => quota?.Windows.Where(w => w.UsedPercent >= 100).ToList() ?? [];

    /// <summary>The menu of a reached limit was seen in the thread. That it closes does not end the limit.</summary>
    /// <param name="resets">When it resets, if the menu tells.</param>
    /// <param name="quota">What is known of its provider's quota.</param>
    public void Observed(string sessionId, DateTimeOffset? resets, ProviderQuota? quota, DateTimeOffset now)
    {
        // Known already, and this menu tells nothing new.
        if (resets is null && LimitedUntil(sessionId, now) is not null) return;
        var used = UsedUp(quota);
        var reset = resets ?? used.Where(w => w.ResetsAt > now.ToUnixTimeMilliseconds()).Select(w => (DateTimeOffset?)DateTimeOffset.FromUnixTimeMilliseconds((long)w.ResetsAt!)).Max();
        seen[sessionId] = (reset is { } at ? at + Margin : now + Untold, now, used.Count > 0);
    }

    /// <summary>A newer reading of the quota ends a limit seen on the screen, when the quota was used up then and is not now.</summary>
    public void Renewed(string sessionId, ProviderQuota? quota)
    {
        if (quota is not null && seen.TryGetValue(sessionId, out var menu) && menu.UsedUp && quota.At > menu.At.ToUnixTimeMilliseconds() && UsedUp(quota).Count == 0) seen.Remove(sessionId);
    }

    /// <summary>The user sent the thread something: a menu seen before says nothing about that.</summary>
    /// <param name="at">When, if that was found out late: a menu seen since then counts.</param>
    public void UserSent(string sessionId, DateTimeOffset? at = null)
    {
        if (seen.TryGetValue(sessionId, out var menu) && !(menu.At > at)) seen.Remove(sessionId);
    }

    /// <summary>What the thread is told after an error of its model's server; of no use once it went on.</summary>
    public static HeldMessage RetryNow(string sessionId, string name, string error, DateTimeOffset now) =>
        new(sessionId, name, "", "Reframe", Retry(error), now.ToUnixTimeMilliseconds(), KeptSince: now.ToUnixTimeMilliseconds(), GoesOn: true);

    /// <summary>What the thread is told after its reset; null without a limit.</summary>
    public HeldMessage? GoOnLater(string sessionId, string name, DateTimeOffset now) => LimitOf(sessionId) is not { } reset ? null
        : new HeldMessage(sessionId, name, "", "Reframe", GoOn, now.ToUnixTimeMilliseconds(), KeptSince: now.ToUnixTimeMilliseconds(), NotBefore: reset.ToUnixTimeMilliseconds(), GoesOn: true);

    /// <summary>The message as it is kept for the next start: with the limit its thread waits for.</summary>
    public HeldMessage Keep(HeldMessage message, DateTimeOffset now) => message with { NotBefore = LimitedUntil(message.TargetId, now)?.ToUnixTimeMilliseconds() };

    /// <summary>A kept message brings the limit back that its thread waited for.</summary>
    public void Restore(HeldMessage message)
    {
        if (message.NotBefore is not { } until) return;
        Restore(message.TargetId, DateTimeOffset.FromUnixTimeMilliseconds(until));
        if (message.GoesOn) told.Add(message.TargetId);
    }

    public void Looked(string sessionId, DateTimeOffset now) => looked[sessionId] = now;

    /// <summary>Until when what waits for the thread is held; null when it goes on. Ask: the host is to be asked now. That is now and then,
    /// as a reset credit can end the limit earlier, and once more when the time has come.</summary>
    public (DateTimeOffset? Until, bool Ask) Holds(string sessionId, DateTimeOffset now)
    {
        if (LimitOf(sessionId) is not { } until) return (null, false);
        var last = looked.GetValueOrDefault(sessionId);
        if (now >= until ? last >= until : now - last < LookEvery) return (until > now ? until : null, false);
        Looked(sessionId, now);
        return (until, true);
    }
}
