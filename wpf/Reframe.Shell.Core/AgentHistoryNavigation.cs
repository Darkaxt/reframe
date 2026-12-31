using System.Text;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

public sealed class AgentHistoryGeneration
{
    long generation;
    public bool IsOpen { get; private set; } = true;
    public long Advance() => ++generation;
    public bool Accepts(long stamp) => IsOpen && stamp == generation;
    public void Close() => IsOpen = false;
}

public static class AgentHistoryQuery
{
    public static string Parse(string args)
    {
        var query = args.Trim();
        if (query.Length > 1 && query[0] == '"' && query[^1] == '"') query = query[1..^1].Trim();
        var stem = query.EndsWith(".jsonl", StringComparison.OrdinalIgnoreCase) ? query[..^6] : query;
        return Guid.TryParseExact(stem, "D", out var id) || Guid.TryParseExact(stem, "N", out id) ? id.ToString() : query;
    }
}

public sealed record AgentHistoryArguments(string Scope, string Query, string? TargetCwd, bool Archived, bool LegacyList)
{
    public static AgentHistoryArguments? Parse(string command, string args)
    {
        var scope = "siblings";
        var archived = false;
        var legacyList = false;
        var values = new List<string>();
        var gaps = new List<string>();
        var i = 0;
        while (i < args.Length)
        {
            var gap = i;
            while (i < args.Length && char.IsWhiteSpace(args[i])) i++;
            if (i == args.Length) break;
            var start = i;
            var quoted = false;
            while (i < args.Length && (quoted || !char.IsWhiteSpace(args[i])))
            {
                if (args[i] == '"') quoted = !quoted;
                i++;
            }
            if (quoted) return null;
            var value = args[start..i];
            if (value is "--current" or "--siblings" or "--all") scope = value[2..];
            else if (command == "/sessions" && value == "--archived") archived = true;
            else
            {
                if (command == "/sessions" && value.StartsWith("--", StringComparison.Ordinal)) legacyList = true;
                values.Add(value);
                gaps.Add(args[gap..start]);
            }
        }
        string Join(int start) => string.Concat(values.Skip(start).Select((v, n) => n == 0 ? v : gaps[start + n] + v));
        if (command == "/resume" && values.Count > 1 && Guid.TryParseExact(AgentHistoryQuery.Parse(values[0]), "D", out var id))
        {
            var cwd = Join(1);
            if (cwd.Length > 1 && cwd[0] == '"' && cwd[^1] == '"') cwd = cwd[1..^1];
            return new(scope, id.ToString(), cwd, false, false);
        }
        return new(scope, AgentHistoryQuery.Parse(Join(0)), null, archived, legacyList && !archived);
    }
}

public sealed record AgentBranchArguments(string? Name = null, string? At = null, bool Before = false)
{
    public static AgentBranchArguments? Parse(string args)
    {
        args = args.Trim();
        if (args.Length == 0) return new();
        var first = args.Split((char[]?)null, 2, StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
        var rest = first.Length == 2 ? first[1] : "";
        if (TryParseCut(first[0], out var at))
            return rest is "" or "--before" ? new(At: at.ToString(), Before: rest == "--before") : null;
        var name = first[0] == "--name" ? rest : args;
        if (first[0] != "--name" && (first[0].StartsWith("--", StringComparison.Ordinal)
            || name.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries).Contains("--before"))) return null;
        return name.Length > 0 && !name.Any(char.IsControl) && Encoding.UTF8.GetByteCount(name) <= 4096 ? new(Name: name) : null;
    }

    static bool TryParseCut(string token, out Guid id)
    {
        // Match uuid::Uuid::parse_str, not the broader Guid.TryParse grammar.
        if (token.Length == 32) return Guid.TryParseExact(token, "N", out id);
        if (token.Length == 38) return Guid.TryParseExact(token, "B", out id);
        if (token.Length == 45 && token.StartsWith("urn:uuid:", StringComparison.Ordinal)) token = token[9..];
        return Guid.TryParseExact(token, "D", out id);
    }
}

public sealed record AgentReplayFragment(int Step, int Part, string Field, int Offset, string Text, bool Complete)
{
    public static AgentReplayFragment? Parse(JsonNode? node)
    {
        if (node is not JsonObject detail || (int?)detail["step"] is not int step || (int?)detail["part"] is not int part
            || (int?)detail["offset"] is not int offset || (string?)detail["text"] is not string text
            || (string?)detail["field"] is not string field || (bool?)detail["complete"] is not bool complete) return null;
        return new(step, part, field, offset, text, complete);
    }

    public AgentReplayBoundary Boundary => new(Part, Field, Offset + Encoding.UTF8.GetByteCount(Text), Complete);

    public bool Follows(AgentReplayBoundary? previous, int step) => Step == step && (previous is not { } boundary
        ? Part == 0 && Offset == 0
        : boundary.Complete ? Part == boundary.Part + 1 && Offset == 0
        : Part == boundary.Part && Field == boundary.Field && Offset == boundary.NextByteOffset);
}

public readonly record struct AgentReplayBoundary(int Part, string Field, int NextByteOffset, bool Complete);
