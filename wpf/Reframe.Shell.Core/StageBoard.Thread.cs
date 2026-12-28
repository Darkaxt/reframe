using System.Globalization;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

public enum StagePhase { Active, Blocked, Done }

/// <summary>One acceptance criterion of a stage issue: a checkbox line and whether it is ticked.</summary>
public sealed record StageCriterion(string Text, bool Met);

/// <summary>The stage a thread works on, as its own record last saw the issue.</summary>
public sealed record ThreadStage(
    int Number,
    string Title,
    string Url,
    StagePhase Phase,
    IReadOnlyList<StageCriterion> Criteria,
    string? Next,
    string? WaitingFor,
    string? Done,
    string? Ci,
    DateTimeOffset? Updated)
{
    public int Met => Criteria.Count(c => c.Met);

    /// <summary>"3 of 8", or null for an issue without criteria.</summary>
    public string? Count => StageBoard.CountText(Met, Criteria.Count);

    /// <summary>The word that goes with <see cref="Icon"/>: neither the state nor a criterion is told by colour alone.</summary>
    public string Word => Phase.ToString();

    public string Icon => Phase switch { StagePhase.Blocked => "■", StagePhase.Done => "✓", _ => "▶" };

    /// <summary>"No update for 4 days", or null while it is current or finished.</summary>
    public string? Stale(DateTimeOffset now) =>
        Phase != StagePhase.Done && Updated is { } at && StageBoard.IsStale(at, now) ? StageBoard.FormatStale(at, now) : null;
}

/// <summary>The stage of one thread, from its record <c>&lt;profile&gt;/stages/&lt;thread id&gt;.json</c>: no GitHub read.</summary>
public static partial class StageBoard
{
    /// <summary>A checkbox item as reframe-host's stage/body.rs takes one: <c>- [ ] R1 …</c>, also numbered or nested.</summary>
    [GeneratedRegex(@"^\s*(?:[-*+]|[0-9]+[.)])[ \t]\s*\[([ xX])\](?:\s+(.*))?$", RegexOptions.CultureInvariant)]
    private static partial Regex CriterionPattern();

    public static string? CountText(int met, int total) => total > 0 ? $"{met} of {total}" : null;

    /// <summary>The checkbox lines of an issue's body, outside code fences.</summary>
    public static IReadOnlyList<StageCriterion> ParseCriteria(string? body)
    {
        var found = new List<StageCriterion>();
        foreach (var line in OutsideFences(body))
            if (CriterionPattern().Match(line.TrimEnd()) is { Success: true } m)
                found.Add(new StageCriterion(m.Groups[2].Value.Replace("**", "").Replace("`", "").Trim(), m.Groups[1].Value != " "));
        return found;
    }

    /// <summary>The lines of a Markdown text that stand in no code fence, without their line ends.</summary>
    static IEnumerable<string> OutsideFences(string? body)
    {
        var fenceChar = '\0';
        var fenceLen = 0;
        foreach (var raw in (body ?? "").Split('\n'))
        {
            var line = raw.TrimEnd('\r');
            var trimmed = line.Trim();
            if (trimmed.Length > 0 && (trimmed[0] == '`' || trimmed[0] == '~'))
            {
                var ch = trimmed[0];
                var run = 0;
                while (run < trimmed.Length && trimmed[run] == ch) run++;
                if (fenceChar != '\0')
                {
                    if (fenceChar == ch && run >= fenceLen && trimmed[run..].Trim().Length == 0)
                    {
                        fenceChar = '\0';
                        fenceLen = 0;
                    }
                    continue;
                }
                if (run >= 3 && (ch == '~' || !trimmed[run..].Contains('`')))
                {
                    fenceChar = ch;
                    fenceLen = run;
                    continue;
                }
            }
            if (fenceChar == '\0') yield return line;
        }
    }

    /// <summary>The stage in a thread's record. Null without one, when another thread took it over, or when the file is
    /// not there or half written, or when GitHub never confirmed it. A finished one stays until the thread takes the next.</summary>
    public static ThreadStage? ReadThread(string file)
    {
        try
        {
            return File.Exists(file) ? ParseThread(ReadShared(file)) : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    public static ThreadStage? ParseThread(string json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object || !TryParseIssue(Str(root, "issue"), out _, out var number)) return null;
            if (!root.TryGetProperty("owner_epoch", out var epoch) || !epoch.TryGetUInt64(out var owned) || owned == 0) return null;
            bool Is(string key) => root.TryGetProperty(key, out var v) && v.ValueKind == JsonValueKind.True;
            // Neither open nor closed: GitHub never confirmed the stage, or it can no longer be used as one.
            if (!Is("open") && !Is("closed")) return null;
            var body = Str(root, "body");
            var state = ParseState(body);
            DateTimeOffset? updated = root.TryGetProperty("updated_ms", out var ms) && ms.TryGetInt64(out var at) && at > 0
                ? DateTimeOffset.FromUnixTimeMilliseconds(at) : state.Updated;
            return new ThreadStage(number, Str(root, "title"), Str(root, "url"),
                !Is("open") ? StagePhase.Done : Is("blocked") ? StagePhase.Blocked : StagePhase.Active,
                ParseCriteria(body), state.Next, state.WaitingFor, state.Done, state.Ci, updated);
        }
        catch (Exception e) when (e is JsonException or InvalidOperationException or ArgumentOutOfRangeException)
        {
            return null;
        }
    }
}
