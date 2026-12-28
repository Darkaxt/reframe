using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>A folder as the file index knows it: its whole size, when it was made and last written itself.</summary>
public sealed record IndexedFolder(string Path, long Bytes, DateTime CreatedUtc, DateTime ModifiedUtc);

/// <summary>
/// Asks an installed Pathweft file index, through its command line, for what walking the disk would take minutes: every
/// folder directly under a root with its whole size, in one query. An answer of null means the index cannot say (not
/// installed, not running, the drive not in it); the ledger then walks the folders it has a record of.
/// </summary>
public sealed class FolderIndex(Func<IReadOnlyList<string>, string?> run)
{
    static readonly TimeSpan Limit = TimeSpan.FromSeconds(20);

    /// <summary>The installed index, or null.</summary>
    public static FolderIndex? Installed()
    {
        var exe = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "Pathweft", "services", "file_index", "pwindex.exe");
        return File.Exists(exe) ? new FolderIndex(args => Run(exe, args)) : null;
    }

    static string? Run(string exe, IReadOnlyList<string> args)
    {
        var answer = ToolProcess.RunAsync(exe, args, Limit).GetAwaiter().GetResult();
        return answer.ExitCode == 0 ? answer.Output : null;
    }

    public List<IndexedFolder>? Children(string root)
    {
        var hits = Query($"folder: parent:\"{root}\"", "--count", "100000");
        return hits?.Select(h => Text(h, "path") is { } path ? new IndexedFolder(path, Number(h, "size"), Time(h, "created"), Time(h, "modified")) : null)
            .OfType<IndexedFolder>().ToList();
    }

    /// <summary>The last write of any file in the folder, or null when it has none. False: the index cannot say.</summary>
    public bool NewestFile(string folder, out DateTime? at)
    {
        at = null;
        var inside = Path.TrimEndingDirectorySeparator(folder) + Path.DirectorySeparatorChar;
        if (Query($"file: \"{inside}\"", "--sort", "modified", "--desc", "--count", "1") is not { } hits) return false;
        if (hits.Count == 0) return true;
        var written = Time(hits[0], "modified");
        if (written == DateTime.MinValue || Text(hits[0], "path")?.StartsWith(inside, StringComparison.OrdinalIgnoreCase) != true) return false;
        at = written;
        return true;
    }

    /// <summary>A folder's whole size, files directly in it included.</summary>
    public long? Size(string folder)
    {
        var parts = run(["sizes", folder])?.Split('\n')[0].Split('\t');
        return parts is { Length: > 1 } && long.TryParse(parts[1].Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out var bytes) ? bytes : null;
    }

    List<JsonObject>? Query(string expression, params string[] options)
    {
        try
        {
            return run(["query", expression, .. options, "--json"]) is { } text && JsonNode.Parse(text) is JsonObject answer
                && answer["ok"]?.GetValueKind() == JsonValueKind.True && answer["hits"] is JsonArray hits
                ? [.. hits.OfType<JsonObject>()]
                : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    static string? Text(JsonObject hit, string key) => hit[key] is JsonValue v && v.TryGetValue<string>(out var text) ? text : null;

    static long Number(JsonObject hit, string key) => hit[key] is JsonValue v && v.TryGetValue<long>(out var number) ? number : 0;

    /// <summary>A Windows file time (100 ns since 1601).</summary>
    static DateTime Time(JsonObject hit, string key) =>
        Number(hit, key) is > 0 and < 2650467743999999999 and var ticks ? DateTime.FromFileTimeUtc(ticks) : DateTime.MinValue;
}
