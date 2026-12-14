using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>Reports a client outside the versions used for the provider format fixtures, at most once per run.</summary>
public sealed class ProviderFormats
{
    // Update these when checking fixtures/formats/ against another version of the client.
    static readonly Version[] CheckedClaude = [new(2, 1, 336)];
    static readonly Version[] CheckedAgy = [new(1, 5, 25)];
    readonly HashSet<(bool Agy, Version Version)> reported = [];

    public string? ClaudeStatusLineNotice(JsonNode? payload) =>
        payload is JsonObject obj && obj["version"] is JsonValue value && value.TryGetValue<string>(out var version)
            ? Notice(agy: false, version) : null;

    public string? Notice(bool agy, string? version)
    {
        if (!Version.TryParse(version, out var current) || current.Build < 0) return null;
        // Windows file metadata often adds a fourth, zero component to the CLI version.
        if (current.Revision == 0) current = new Version(current.Major, current.Minor, current.Build);
        var known = agy ? CheckedAgy : CheckedClaude;
        if (known.Contains(current)) return null;
        lock (reported)
            if (!reported.Add((agy, current))) return null;
        var client = agy ? "Antigravity CLI" : "Claude Code";
        var comparison = current > known[^1] ? "is newer than" : "is not among";
        return $"formats: {client} {current} {comparison} the versions checked ({string.Join(", ", known.AsEnumerable())}); watch for hook or transcript changes";
    }
}
