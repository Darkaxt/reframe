using System.Globalization;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

// W12 of #867: a manager thread's own share of committed lines vs its workers over the last 7 days
// (docs/manager-work-spec.md). Pure parsing, formatting and hourly refresh gate, testable without a window.

public sealed record CommitLines(long Product, long Tests);

public sealed record ManagerCommitShare(string Id, CommitLines Own, CommitLines Others)
{
    public bool Any => Own.Product > 0 || Own.Tests > 0 || Others.Product > 0 || Others.Tests > 0;
}

public static class CommitShare
{
    static readonly CultureInfo En = CultureInfo.GetCultureInfo("en-US");

    static string N(long n) => n.ToString("N0", En);

    static long Long(JsonNode? n) => n is JsonValue v
        ? (v.TryGetValue<long>(out var l) ? l : v.TryGetValue<int>(out var i) ? i : v.TryGetValue<double>(out var d) ? (long)d : 0)
        : 0;

    static CommitLines ParseLines(JsonNode? n) => new(
        Math.Max(0, Long(n?["product"])),
        Math.Max(0, Long(n?["tests"])));

    /// <summary>Parses <c>commits.share</c>'s <c>{ "managers": [...] }</c> answer into a map keyed by manager thread id.</summary>
    public static IReadOnlyDictionary<string, ManagerCommitShare> Parse(JsonNode? node)
    {
        var result = new Dictionary<string, ManagerCommitShare>(StringComparer.Ordinal);
        var list = node as JsonArray ?? (node as JsonObject)?["managers"] as JsonArray;
        if (list is null) return result;
        foreach (var item in list)
        {
            if (item is not JsonObject obj) continue;
            var id = (string?)obj["id"];
            if (string.IsNullOrWhiteSpace(id)) continue;
            result[id] = new ManagerCommitShare(id, ParseLines(obj["own"]), ParseLines(obj["others"]));
        }
        return result;
    }

    /// <summary>The tooltip and screen-reader sentence for a manager's sidebar row, or empty when there is no activity.</summary>
    public static string Line(ManagerCommitShare? share)
    {
        if (share is null || !share.Any) return "";
        var unit = share.Own.Product == 1 ? "line" : "lines";
        return $"Committed itself in 7 days: {N(share.Own.Product)} {unit} of code, {N(share.Own.Tests)} of tests; its workers: {N(share.Others.Product)} and {N(share.Others.Tests)}";
    }
}

/// <summary>Caches <c>commits.share</c> per window: asked at most once an hour and only while the window is shown.
/// Older hosts that answer <c>unknown-method</c> are remembered without error.</summary>
public sealed class CommitShareCache(TimeSpan? minInterval = null)
{
    static readonly IReadOnlyDictionary<string, ManagerCommitShare> Empty = new Dictionary<string, ManagerCommitShare>(StringComparer.Ordinal);
    readonly TimeSpan interval = minInterval ?? TimeSpan.FromHours(1);
    DateTimeOffset? lastAsked;
    bool unsupported;
    bool loading;

    public IReadOnlyDictionary<string, ManagerCommitShare> Shares { get; private set; } = Empty;
    public bool Unsupported => unsupported;

    public async Task<bool> RefreshIfDueAsync(Func<Task<JsonNode?>> fetch, bool windowVisible, DateTimeOffset now)
    {
        if (!windowVisible || unsupported || loading) return false;
        if (lastAsked is { } last && now - last < interval) return false;
        loading = true;
        try
        {
            var raw = await fetch();
            Shares = CommitShare.Parse(raw);
            lastAsked = now;
            return true;
        }
        catch (HostServiceException e) when (string.Equals(e.Code, "unknown-method", StringComparison.OrdinalIgnoreCase))
        {
            unsupported = true;
            Shares = Empty;
            return false;
        }
        catch (HostServiceException)
        {
            lastAsked = now;
            return false;
        }
        finally
        {
            loading = false;
        }
    }
}
