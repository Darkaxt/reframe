using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>A failed request as the chat shows it: what failed, the provider's own words, everything it sent, and for a usage
/// limit when it ends.</summary>
public sealed partial record ChatError(string Title, string Message, string Raw, bool Limit = false, string? Until = null)
{
    [GeneratedRegex(@"\bresets?\s+(?:at\s+)?([^·\n]+?)\s*(?:·|$)", RegexOptions.IgnoreCase | RegexOptions.Multiline)] private static partial Regex Reset();
    [GeneratedRegex(@"^(?:API Error:?|API error \(attempt \d+\):)\s*(?:\d{3}\b)?\s*", RegexOptions.IgnoreCase)] private static partial Regex Lead();

    /// <summary>From what the client wrote, and the kind of failure it named.</summary>
    public static ChatError From(string kind, string text)
    {
        var raw = text.Trim();
        var message = Lead().Replace(Inner(raw) ?? raw, "").Trim();
        if (message.Length == 0) message = raw;
        bool Has(params string[] words) => words.Any(w => raw.Contains(w, StringComparison.OrdinalIgnoreCase));
        var limit = kind == "usage_limit_reached" || Has("hit your", "usage limit", "RESOURCE_EXHAUSTED") && Has("limit", "quota", "EXHAUSTED");
        var until = limit && Reset().Match(raw) is { Success: true } m ? m.Groups[1].Value : null;
        var title = limit ? "Usage limit reached"
            : kind is "authentication_failed" or "oauth_org_not_allowed" || Has("authentication", "unauthorized", "please run /login", "invalid api key", "UNAUTHENTICATED") ? "Sign-in needed"
            : kind == "billing_error" || Has("credit balance") ? "Payment needed"
            : kind == "rate_limit" || Has("rate limit", "too many requests") ? "Too many requests"
            : Has("connection", "connect ", "ECONN", "ENOTFOUND", "no such host", "dial tcp", "timed out", "timeout", "network", "socket") ? "Connection failed"
            : kind is "server_error" or "overloaded" || Has("overloaded", "unavailable", "internal server error", "UNAVAILABLE") ? "The provider is not available"
            : kind == "invalid_request" ? "The provider refused the request"
            : "The request failed";
        return new ChatError(title, message, raw, limit, until);
    }

    /// <summary>The message inside the JSON a provider answers an error with, however deep.</summary>
    static string? Inner(string text)
    {
        var at = text.IndexOf('{');
        if (at < 0) return null;
        try
        {
            using var doc = JsonDocument.Parse(text[at..(text.LastIndexOf('}') + 1)]);
            return Message(doc.RootElement, 0);
        }
        catch (Exception e) when (e is JsonException or ArgumentOutOfRangeException)
        {
            return null;
        }
    }

    static string? Message(JsonElement e, int depth)
    {
        if (e.ValueKind != JsonValueKind.Object || depth > 6) return null;
        foreach (var name in (string[])["error", "message", "detail"])
            if (e.TryGetProperty(name, out var v))
            {
                if (v.ValueKind == JsonValueKind.Object && Message(v, depth + 1) is { } inner) return inner;
                if (v.ValueKind == JsonValueKind.String && v.GetString() is { Length: > 0 } s)
                    return s.TrimStart().StartsWith('{') ? Inner(s) ?? s : s;
            }
        return null;
    }
}
