using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

// Subscription quota windows as their sources report them (a port of src/shared/quota.ts): the host's quota readings
// (rust/reframe-services/src/usage.rs, in the shape of LLM Coordinator's `usage quota`; an older host's Coordinator
// snapshot too) for Codex, Claude and Antigravity. The shell reads them through the host's `quota.codex`
// (docs/ptyhost-protocol.md); it never reads Claude Code's credentials or asks a usage API.

/// <summary>A window: <c>Id</c> stable per source ("five_hour", "codex:10080"); <c>Minutes</c> its length when known;
/// <c>UsedPercent</c> 0..100; <c>ResetsAt</c> ms since the epoch, when known.</summary>
public sealed record QuotaWindow(string Id, double? Minutes, double UsedPercent, double? ResetsAt);

/// <summary>One subscription's windows ("claude", "codex", "gemini" or "antigravity") and when the source last reported them (ms).</summary>
public sealed record ProviderQuota(string Source, IReadOnlyList<QuotaWindow> Windows, double At);

public sealed record ObservedQuota(IReadOnlyList<QuotaWindow> Windows, double At);

/// <summary>An item of LLM Coordinator's reset and news feed (the host's usage_feed.rs): its provider (codex, claude,
/// antigravity), whether it is news (else usage: a reset, an announced or possible one), title, https link, when it
/// was published (unix ms) and description.</summary>
/// <summary>A feed item; <see cref="Kind"/> is resets.pro's (reset, announced, changed...), <see cref="ExpectedAt"/> (ms)
/// when an announced reset is expected, if its text says; <see cref="Multiplier"/> the limits boost a change announces
/// ("up to 2x") and <see cref="BoostUntil"/> (ms) when it ends, if its text says.</summary>
public sealed record FeedItem(string Provider, bool News, string Title, string? Link, double PublishedAt, string? Description,
    string? Kind = null, double? ExpectedAt = null, double? Multiplier = null, double? BoostUntil = null);

public static class Quota
{
    static double? Finite(JsonNode? node) =>
        node is JsonValue v && v.GetValueKind() == JsonValueKind.Number && v.GetValue<double>() is var d && double.IsFinite(d) ? d : null;

    static double ClampPercent(double value) => Math.Min(100, Math.Max(0, value));

    /// <summary>Seconds or milliseconds since the epoch, or an ISO string, as ms.</summary>
    static double? Time(JsonNode? node)
    {
        if (Finite(node) is { } n) return n < 1e12 ? n * 1000 : n;
        if (node is JsonValue v && v.GetValueKind() == JsonValueKind.String
            && DateTimeOffset.TryParse(v.GetValue<string>(), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var parsed))
            return parsed.ToUnixTimeMilliseconds();
        return null;
    }

    /// <summary>How much older than its source's latest reading a window may be (ms).</summary>
    const double StaleAfterMs = 30 * 60_000;

    /// <summary>Whether a provider refuses for its limit now, as the host keeps it, and until when (ms) if it said so.</summary>
    public readonly record struct Refusal(bool Holds, double? Until);

    /// <summary>The refusal of <paramref name="provider"/> in a <c>quota.codex</c> answer's usage; null when the answer does not name it.</summary>
    public static Refusal? RefusalOf(JsonNode? raw, string provider)
    {
        if ((Usage(raw) as JsonObject)?["providers"] is not JsonArray providers) return null;
        foreach (var item in providers.OfType<JsonObject>())
            if (item["id"] is JsonValue id && id.GetValueKind() == JsonValueKind.String && id.GetValue<string>() == provider)
                return item["refused"] is JsonObject refused ? new(true, Time(refused["until"])) : new(false, null);
        return null;
    }

    static readonly Dictionary<string, double> ClaudeMinutes = new() { ["five_hour"] = 300, ["seven_day"] = 10080 };

    static List<QuotaWindow> Shortest(IEnumerable<QuotaWindow> windows) =>
        windows.OrderBy(w => w.Minutes ?? double.PositiveInfinity).ToList();

    /// <summary>parseClaudeRateLimits: <c>rate_limits</c> of Claude Code's status line input.</summary>
    public static List<QuotaWindow> ParseClaudeRateLimits(JsonNode? raw)
    {
        if (raw is not JsonObject o) return [];
        var windows = new List<QuotaWindow>();
        foreach (var (id, entry) in o)
        {
            if (entry is not JsonObject e || Finite(e["used_percentage"]) is not { } used) continue;
            windows.Add(new QuotaWindow(id, ClaudeMinutes.TryGetValue(id, out var m) ? m : null, ClampPercent(used), Time(e["resets_at"])));
        }
        return Shortest(windows);
    }

    // `usage quota` answers { ok, quota: { providers } }; the older snapshot { ok, usage: { providers | buckets } }.
    static JsonNode? Usage(JsonNode? raw) => raw is JsonObject o && o["quota"] is JsonObject quota ? quota
        : raw is JsonObject u && u.ContainsKey("usage") && u["usage"] is not null ? u["usage"] : raw;

    /// <summary>parseCoordinatorProviders: the quota per provider (codex, claude) of a <c>usage.snapshot</c> answer, each
    /// window from its last point.</summary>
    public static Dictionary<string, ObservedQuota> ParseCoordinatorProviders(JsonNode? raw)
    {
        var quotas = new Dictionary<string, ObservedQuota>();
        if ((Usage(raw) as JsonObject)?["providers"] is not JsonArray providers) return quotas;
        foreach (var provider in providers.OfType<JsonObject>())
        {
            var source = provider["id"] is JsonValue idValue && idValue.GetValueKind() == JsonValueKind.String ? idValue.GetValue<string>() : null;
            if (source is not ("codex" or "claude" or "antigravity") || provider["windows"] is not JsonArray list) continue;
            // Times in milliseconds (`usage quota` gives seconds).
            var observedAt = Time(provider["observedAt"]);
            var found = new Dictionary<string, (double? At, List<QuotaWindow> Windows)>();
            foreach (var window in list.OfType<JsonObject>())
            {
                // Antigravity's windows come in two buckets, each with a 5-hour and a weekly window: its Gemini models
                // ("gemini") and the other models it serves ("3p"), shown as two sources.
                var key = source != "antigravity" ? source
                    : window["bucket"] is JsonValue bucket && bucket.GetValueKind() == JsonValueKind.String && bucket.GetValue<string>() == "gemini" ? "gemini" : "antigravity";
                if (!found.TryGetValue(key, out var entry)) entry = (observedAt, []);
                // Codex's further limits (other buckets) are not its meters.
                if (source == "codex" && window["bucket"] is JsonValue other && other.GetValueKind() == JsonValueKind.String && other.GetValue<string>() != "codex") continue;
                // A window not reported since it reset is unknown, not full: left out.
                if (window["status"] is JsonValue s && s.GetValueKind() == JsonValueKind.String && s.GetValue<string>() != "current") continue;
                // Nor one the source's latest reading no longer has (a window of an earlier plan, say): all of a
                // source's windows come in the same reading, so one read well before the others is a leftover.
                if (Time(window["observedAt"]) is { } seen && observedAt is { } latest && latest - seen > StaleAfterMs) continue;
                var last = (window["points"] as JsonArray)?.LastOrDefault() as JsonObject;
                if ((Finite(last?["remaining"]) ?? Finite(window["remaining"]) ?? Finite(window["remainingPercent"])) is not { } remaining) continue;
                if (Time(last?["t"]) is { } t && (entry.At is null || t > entry.At)) entry.At = t;
                var minutes = Finite(window["windowMinutes"]);
                var name = window["id"] is JsonValue w && w.GetValueKind() == JsonValueKind.String ? w.GetValue<string>() : "";
                entry.Windows.Add(new QuotaWindow($"{key}:{(minutes is { } m ? Number(m) : name)}", minutes, ClampPercent(100 - remaining), Time(window["resetAt"] ?? window["resetsAt"])));
                found[key] = entry;
            }
            foreach (var (key, entry) in found)
                if (entry.Windows.Count > 0 && entry.At is { } observed) quotas[key] = new ObservedQuota(Shortest(entry.Windows), observed);
        }
        return quotas;
    }

    /// <summary>The feed of a <c>quota.codex</c> answer's usage (<c>feed</c>); null when the host sends none (an older
    /// one), so what is shown stays.</summary>
    public static List<FeedItem>? ParseFeed(JsonNode? usage)
    {
        if (usage is not JsonObject o || o["feed"] is not JsonArray list) return null;
        static string? Str(JsonNode? n) => n is JsonValue v && v.GetValueKind() == JsonValueKind.String ? v.GetValue<string>() : null;
        var items = new List<FeedItem>();
        foreach (var item in list.OfType<JsonObject>())
        {
            if (Str(item["provider"]) is not { } provider || Str(item["title"]) is not { Length: > 0 } title || Finite(item["publishedAt"]) is not { } at) continue;
            var link = Str(item["link"]) is { } l && l.StartsWith("https://", StringComparison.Ordinal) ? l : null;
            items.Add(new FeedItem(provider, Str(item["category"]) == "news", title, link, at * 1000, Str(item["description"]),
                Str(item["kind"]), Finite(item["expectedAt"]) * 1000, Finite(item["multiplier"]), Finite(item["boostUntil"]) * 1000));
        }
        return items;
    }

    /// <summary>When the newest announced reset among <paramref name="items"/> (one source's) is expected (ms): while it is
    /// still ahead and no reset was reported or weekly window started for it after it was announced; else null.</summary>
    public static double? PendingReset(IEnumerable<FeedItem> items, IEnumerable<QuotaWindow> windows, double now)
    {
        var list = items as IReadOnlyCollection<FeedItem> ?? items.ToList();
        var announced = list.Where(i => i.Kind == "announced").MaxBy(i => i.PublishedAt);
        if (announced?.ExpectedAt is not { } at || at <= now) return null;
        if (AnnouncementArrived(announced, windows, now)) return null;
        return list.Any(i => IsPublishedReset(i, now) && i.PublishedAt > announced.PublishedAt) ? null : at;
    }

    /// <summary>A feed item's mark in Segoe Fluent Icons by its kind: Megaphone for an announced reset, Refresh for a reset,
    /// Edit for changed limits, Info for anything else.</summary>
    public static string FeedGlyph(string? kind) => kind switch
    {
        "announced" => "\uE789",
        "reset" => "\uE72C",
        "changed" => "\uE70F",
        _ => "\uE946",
    };

    /// <summary>The newest limits boost among <paramref name="items"/> (one source's) still running at <paramref name="now"/>
    /// (ms): its item; one without an end is not shown as running.</summary>
    public static FeedItem? ActiveBoost(IEnumerable<FeedItem> items, double now) =>
        items.Where(i => i.Multiplier is > 1 && i.BoostUntil > now && i.PublishedAt <= now).MaxBy(i => i.PublishedAt);

    /// <summary>The length of the weekly window (minutes): the one resets renew.</summary>
    const double WeekMinutes = 10080;
    const double DayMs = 24 * 60 * 60_000d;
    const double EarlyResetMarginMs = 2 * 60 * 60_000d;

    /// <summary>Whether an announced reset already arrived: the provider's weekly window started after the announcement
    /// was published, at or before <paramref name="now"/>, and no earlier than 2 hours before its expected time.</summary>
    static bool AnnouncementArrived(FeedItem announced, IEnumerable<QuotaWindow> windows, double now)
    {
        if (announced.ExpectedAt is not { } expected) return false;
        var earliest = expected - EarlyResetMarginMs;
        return windows.Any(w => w.Minutes == WeekMinutes
            && StartedAt(w, now) is { } start && start > announced.PublishedAt && start >= earliest);
    }

    /// <summary>When the weekly window started, from its reset; null when that is still to come (the reset is more than a week
    /// away, as after a clock change): nothing began yet.</summary>
    static double? StartedAt(QuotaWindow window, double now) =>
        window.ResetsAt - WeekMinutes * 60_000 is { } start && start <= now ? start : null;

    /// <summary>Whether <paramref name="item"/>, one of <paramref name="items"/> (its source's), has no effect any more at
    /// <paramref name="now"/> (ms): a boost that ended; an announced reset whose time passed or that was followed by a
    /// reset; a reset followed by another, or whose weekly quota has been renewed since. A weekly window opens at the
    /// first use after a reset, so only one opened more than a day later counts as the next one. Any other news stays.</summary>
    public static bool Spent(FeedItem item, IEnumerable<FeedItem> items, IEnumerable<QuotaWindow> windows, double now)
    {
        if (item.BoostUntil is { } until) return until <= now;
        var replaced = items.Any(i => IsPublishedReset(i, now) && i.PublishedAt > item.PublishedAt);
        if (item.Kind == "announced") return replaced || item.ExpectedAt <= now || AnnouncementArrived(item, windows, now);
        if (!IsPublishedReset(item, now)) return false;
        return replaced || now - item.PublishedAt >= WeekMinutes * 60_000
            || windows.Any(w => w.Minutes == WeekMinutes && StartedAt(w, now) > item.PublishedAt + DayMs);
    }

    // A provider's own reset may be classed as other news ("Holiday Gemini quota reset in Antigravity").
    static bool IsPublishedReset(FeedItem item, double now) =>
        item.PublishedAt <= now && (item.Kind == "reset" || (item.Kind == "other" && ResetWord.IsMatch(item.Title)));

    static readonly Regex ResetWord = new(@"\breset\b", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);

    /// <summary>"2", "1.5": a multiplier as the boost line shows it.</summary>
    public static string Factor(double multiplier) => multiplier.ToString("0.##", CultureInfo.InvariantCulture);

    /// <summary>The source heading a feed item goes under: Antigravity's under its Gemini models' when shown.</summary>
    public static string FeedSource(FeedItem item, IEnumerable<string> shown) =>
        item.Provider != "antigravity" ? item.Provider : shown.Contains("gemini") ? "gemini" : "antigravity";

    /// <summary>The sources only LLM Coordinator reports: Antigravity's Gemini models and its other models.</summary>
    public static readonly string[] CoordinatorOnly = ["gemini", "antigravity"];

    /// <summary>coordinatorQuotaIsNewer: the Coordinator's Claude quota replaces the shown one only when newer.</summary>
    public static bool CoordinatorQuotaIsNewer(ProviderQuota? shown, ObservedQuota observed) => shown is null || observed.At > shown.At;

    /// <summary>parseCoordinatorUsage: the Codex windows (its provider, else an older Coordinator's buckets, the one
    /// observed last per window).</summary>
    public static List<QuotaWindow> ParseCoordinatorUsage(JsonNode? raw)
    {
        if (ParseCoordinatorProviders(raw).TryGetValue("codex", out var codex)) return [.. codex.Windows];
        if ((Usage(raw) as JsonObject)?["buckets"] is not JsonArray buckets) return [];
        var latest = new Dictionary<string, (double At, QuotaWindow Window)>();
        foreach (var bucket in buckets.OfType<JsonObject>())
        {
            var last = (bucket["points"] as JsonArray)?.LastOrDefault() as JsonObject;
            if (Finite(last?["remaining"]) is not { } remaining || Finite(last?["t"]) is not { } at) continue;
            var minutes = Finite(bucket["windowMinutes"]);
            var name = bucket["id"] is JsonValue b && b.GetValueKind() == JsonValueKind.String ? b.GetValue<string>() : "codex";
            var id = $"{name}:{(minutes is { } m ? Number(m) : "")}";
            if (latest.TryGetValue(id, out var prior) && prior.At >= at) continue;
            latest[id] = (at, new QuotaWindow(id, minutes, ClampPercent(100 - remaining), Time(bucket["resetAt"])));
        }
        return Shortest(latest.Values.Select(e => e.Window));
    }

    /// <summary>A number as JavaScript writes it in a string (10080, 1.5).</summary>
    static string Number(double value) => value.ToString("R", CultureInfo.InvariantCulture);

    /// <summary>windowLabel: "5h", "7d", "90m" ("" without a length).</summary>
    public static string WindowLabel(double? minutes)
    {
        if (minutes is not { } m || m == 0) return "";
        if (m % 1440 == 0) return $"{Number(m / 1440)}d";
        if (m % 60 == 0) return $"{Number(m / 60)}h";
        return $"{Number(m)}m";
    }

    /// <summary>quotaLevel: "ok", "warn" from 70 %, "danger" from 90 %.</summary>
    public static string Level(double usedPercent) => usedPercent >= 90 ? "danger" : usedPercent >= 70 ? "warn" : "ok";

    /// <summary>untilLabel: "3d 4h", "2h 10m", "12m" ("&lt;1m" when due).</summary>
    public static string UntilLabel(double resetsAt, double now)
    {
        var minutes = (long)Math.Max(0, Math.Floor((resetsAt - now) / 60_000));
        if (minutes < 1) return "<1m";
        long days = minutes / 1440, hours = minutes % 1440 / 60, mins = minutes % 60;
        if (days > 0) return hours > 0 ? $"{days}d {hours}h" : $"{days}d";
        if (hours > 0) return mins > 0 ? $"{hours}h {mins}m" : $"{hours}h";
        return $"{mins}m";
    }

    /// <summary>Math.round for a percentage (half up, as JavaScript rounds).</summary>
    public static int Percent(double usedPercent) => (int)Math.Floor(usedPercent + 0.5);
}

/// <summary>
/// The quota the session list shows (app.ts setQuota / watchCoordinatorQuota): per source, the latest; the Codex
/// windows from each Coordinator read, its Claude ones only when newer than what is shown. <see cref="Set"/> says
/// whether the shown windows changed.
/// </summary>
public sealed class QuotaBoard
{
    readonly Dictionary<string, ProviderQuota> quotas = [];

    public IReadOnlyList<ProviderQuota> Shown => [.. quotas.Values.OrderBy(q => q.Source, StringComparer.Ordinal).Where(q => q.Windows.Count > 0)];

    /// <summary>LLM Coordinator's reset and news feed, newest first per provider, as last read.</summary>
    public IReadOnlyList<FeedItem> Feed { get; private set; } = [];

    /// <summary>Drops the windows whose reset passed by <paramref name="now"/> (ms): not reported since, they are
    /// unknown, not full. Whether the shown windows changed.</summary>
    public bool Expire(double now)
    {
        var changed = false;
        foreach (var quota in quotas.Values.ToList())
        {
            var left = quota.Windows.Where(w => w.ResetsAt is not { } at || at > now).ToList();
            if (left.Count != quota.Windows.Count) changed |= Set(quota with { Windows = left });
        }
        return changed;
    }

    public bool Set(ProviderQuota next)
    {
        var before = quotas.GetValueOrDefault(next.Source);
        quotas[next.Source] = next;
        return before is null || !before.Windows.SequenceEqual(next.Windows);
    }

    /// <summary>The <c>rate_limits</c> of a session's status line input (a <c>StatusLine</c> hook), at
    /// <paramref name="now"/>: whether the shown windows changed.</summary>
    public bool ApplyStatusLine(JsonNode? rateLimits, double now)
    {
        var windows = Quota.ParseClaudeRateLimits(rateLimits);
        return windows.Count > 0 && Set(new ProviderQuota("claude", windows, now));
    }

    /// <summary>A <c>quota.codex</c> answer's usage, read at <paramref name="now"/>: whether the shown windows changed.
    /// No usage (the read failed) changes nothing: what was shown stays until a read works again. Codex is shown as of
    /// its reading (an older Coordinator's buckets: as of the read); a reading without a current Codex window clears it.</summary>
    public bool ApplyCoordinator(JsonNode? usage, double now)
    {
        if (usage is null) return false;
        var changed = false;
        List<QuotaWindow> codex;
        try
        {
            codex = Quota.ParseCoordinatorUsage(usage);
        }
        catch (Exception e) when (e is InvalidOperationException or FormatException)
        {
            codex = [];
        }
        var at = Quota.ParseCoordinatorProviders(usage).TryGetValue("codex", out var read) ? read.At : now;
        if (codex.Count > 0) changed |= Set(new ProviderQuota("codex", codex, at));
        else if (quotas.ContainsKey("codex")) changed |= Set(new ProviderQuota("codex", [], now));
        if (Quota.ParseCoordinatorProviders(usage).TryGetValue("claude", out var claude)
            && Quota.CoordinatorQuotaIsNewer(quotas.GetValueOrDefault("claude"), claude))
            changed |= Set(new ProviderQuota("claude", claude.Windows, claude.At));
        if (Quota.ParseFeed(usage) is { } feed && !feed.SequenceEqual(Feed))
        {
            Feed = feed;
            changed = true;
        }
        // Shown while the Coordinator reports them: once their windows are no longer current (agy has not run since
        // they reset), they go.
        var providers = Quota.ParseCoordinatorProviders(usage);
        foreach (var source in Quota.CoordinatorOnly)
            changed |= providers.TryGetValue(source, out var observed)
                ? Set(new ProviderQuota(source, observed.Windows, observed.At))
                : quotas.ContainsKey(source) && Set(new ProviderQuota(source, [], now));
        return changed;
    }
}
