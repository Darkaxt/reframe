using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>Where the ledger's parts are.</summary>
/// <param name="Owners">The host's <c>scratch-owners.json</c>: whose each Temp folder is, for its delete guard.</param>
/// <param name="Records">The host's <c>folder-ledger.json</c>: who made a folder, for which project and when.</param>
/// <param name="Sizes">The profile's weekly sizes (<see cref="FolderSizes"/>).</param>
public sealed record LedgerPlaces(IReadOnlyList<LedgerRoot> Roots, string Owners, string Records, string Sizes)
{
    public static LedgerPlaces Of(string profileDir, IEnumerable<string>? added)
    {
        var host = HostFiles.HostDir(profileDir);
        return new(LedgerRoots.All(added), Path.Combine(host, "scratch-owners.json"), Path.Combine(host, "folder-ledger.json"), Path.Combine(profileDir, "folder-sizes.json"));
    }
}

/// <summary>What the ledger says of a folder, the ones to look at first in this order.</summary>
public enum FolderState
{
    /// <summary>The end its file names has come.</summary>
    Expired,
    /// <summary>In a Temp root, without a file, and untouched for long (<see cref="ThreadDisk.Forgotten"/>).</summary>
    Forgotten,
    /// <summary>Outside the Temp roots and without a file.</summary>
    Undeclared,
    /// <summary>In a Temp root and without a file.</summary>
    Disposable,
    /// <summary>Its file wants it kept, for good or until an end that has not come.</summary>
    Kept,
}

/// <summary>One folder directly under a root.</summary>
/// <param name="ThreadId">Who made it; null when nobody knows.</param>
/// <param name="ThreadName">That thread's name; null when it is no longer in Reframe.</param>
/// <param name="NewestUtc">Its last write; null when that is not known (the index did not answer and nobody recorded it).</param>
/// <param name="End">When it may go, in words.</param>
/// <param name="Growth">Bytes more (or fewer) than at <see cref="LedgerReport.ComparedWith"/>; null when it was not measured then.</param>
public sealed record LedgerFolder(string Path, LedgerRoot Root, string? ThreadId, string? ThreadName, string? Project, DateTime CreatedUtc,
    long Bytes, DateTime? NewestUtc, FolderTerm Term, FolderState State, string End, long? Growth)
{
    public bool Forgotten => State == FolderState.Forgotten;
    public bool Kept => State == FolderState.Kept;
}

/// <summary>A root as a whole.</summary>
/// <param name="Bytes">Null when only the index could say and it cannot.</param>
/// <param name="Listed">Every folder in it is listed, not only the recorded ones.</param>
public sealed record LedgerRootSize(LedgerRoot Root, long? Bytes, long? Growth, bool Listed);

/// <param name="Roots">The roots that are there now (an external drive may be away).</param>
/// <param name="ComparedWith">When the sizes were taken that <see cref="LedgerFolder.Growth"/> compares with.</param>
public sealed record LedgerReport(IReadOnlyList<LedgerFolder> Folders, IReadOnlyList<LedgerRootSize> Roots, DateTimeOffset? ComparedWith)
{
    public static readonly LedgerReport Empty = new([], [], null);
}

/// <summary>
/// The folders directly under the roots (<see cref="LedgerRoots"/>): who made each, what for, until when, how large it is
/// and how it grows. The host records the makers as it sees them; the folder's own file says the rest
/// (<see cref="FolderTerm"/>). Reads only: Reframe deletes no folder.
/// </summary>
public static class FolderLedger
{
    /// <summary>The Coordinator's gate folders are its own business (the delete guard never records them either).</summary>
    const string NotListed = "llm-coordinator";
    /// <summary>A folder outside Temp made this long after a command named it was hardly made by that command.</summary>
    static readonly TimeSpan MadeWithin = TimeSpan.FromDays(1);

    sealed record Maker(string Thread, string? Project, DateTimeOffset? At);
    sealed record Child(string Path, long Bytes, DateTime CreatedUtc, DateTime? NewestUtc);

    /// <param name="index">The file index; without it only recorded folders are listed, each walked.</param>
    /// <param name="published">Whether a repository's release is published (null: cannot tell).</param>
    public static LedgerReport Read(LedgerPlaces places, IReadOnlyCollection<DiskThreadInfo> threads, DateTimeOffset now,
        FolderIndex? index = null, Func<string, string, bool?>? published = null)
    {
        var known = threads.GroupBy(t => t.SessionId, StringComparer.Ordinal).ToDictionary(g => g.Key, g => g.First(), StringComparer.Ordinal);
        var makers = Makers(places);
        var before = FolderSizes.Before(FolderSizes.Load(places.Sizes), now);
        var folders = new List<LedgerFolder>();
        var roots = new List<LedgerRootSize>();
        // An index that failed to answer once is not asked for the next folder: each may take it as long as it may take at most.
        var asks = index is not null;
        foreach (var root in places.Roots)
        {
            if (!Directory.Exists(root.Path)) continue;
            var recorded = makers.Where(m => Same(Path.GetDirectoryName(m.Key), root.Path)).ToDictionary(m => m.Key, m => m.Value, StringComparer.OrdinalIgnoreCase);
            var (children, listed) = Children(root, recorded.Keys, index);
            long? was = null;
            var measured = before is not null && before.Roots.TryGetValue(root.Path, out was);
            // Newest writes are asked for one folder at a time: a few at once, as most of the time is waiting.
            folders.AddRange(children.AsParallel().AsOrdered().WithDegreeOfParallelism(4).Select(child =>
            {
                var maker = recorded.GetValueOrDefault(child.Path);
                var newest = child.NewestUtc;
                if (newest is null && Volatile.Read(ref asks))
                {
                    if (index!.NewestFile(child.Path, out var file))
                    {
                        var own = Directory.GetLastWriteTimeUtc(child.Path);
                        newest = file > own ? file : own;
                    }
                    else Volatile.Write(ref asks, false);
                }
                // As without an index: the recorded ones are walked. Of any other the age stays unknown.
                if (newest is null && maker is not null) newest = ThreadFiles.Walk(child.Path).NewestUtc;
                // A copied file may carry a time that has not come yet.
                if (newest > now.UtcDateTime) newest = now.UtcDateTime;
                if (maker is { At: { } at } && !root.Temp && child.CreatedUtc - at.UtcDateTime > MadeWithin) maker = null;
                var thread = maker is null ? null : known.GetValueOrDefault(maker.Thread);
                var term = FolderTerm.Read(child.Path);
                var (end, over) = End(term, root, child.Path, now, published);
                var state = term.Kind != TermKind.None ? over ? FolderState.Expired : FolderState.Kept
                    : !root.Temp ? FolderState.Undeclared
                    // Nobody's: as an open thread's, whose folder is given the longest.
                    : newest is { } touched && ThreadDisk.Forgotten(maker is null ? "open" : thread?.Lifecycle, touched, now) ? FolderState.Forgotten : FolderState.Disposable;
                long? growth = !measured ? null
                    : before!.Folders.TryGetValue(child.Path, out var bytes) ? child.Bytes - bytes
                    : child.CreatedUtc > before.At.UtcDateTime ? child.Bytes : null;
                return new LedgerFolder(child.Path, root, maker?.Thread, thread?.Name, maker?.Project ?? thread?.Folder, child.CreatedUtc,
                    child.Bytes, newest, term, state, end, growth);
            }));
            var whole = listed && asks ? index!.Size(root.Path) : null;
            roots.Add(new LedgerRootSize(root, whole, whole - was, listed));
        }
        return new LedgerReport([.. folders.OrderBy(f => f.State is FolderState.Kept ? FolderState.Disposable : f.State).ThenByDescending(f => f.Bytes)], roots, before?.At);
    }

    /// <summary>The folders under a root: all of them from the index, or the recorded ones walked. A recorded entry the
    /// index does not list is walked too: made a moment ago. The guard also records files directly in a Temp root: they are
    /// no folders.</summary>
    static (List<Child> Children, bool Listed) Children(LedgerRoot root, IEnumerable<string> recorded, FolderIndex? index)
    {
        var listed = index?.Children(root.Path);
        // An index without that drive answers with nothing.
        if (listed is { Count: 0 } && Directory.EnumerateDirectories(root.Path).Any()) listed = null;
        var children = (listed ?? []).Where(c => Listed(c.Path) && Directory.Exists(c.Path)).Select(c => new Child(c.Path, c.Bytes, c.CreatedUtc, null)).ToList();
        var there = children.Select(c => c.Path).ToHashSet(StringComparer.OrdinalIgnoreCase);
        foreach (var path in recorded.Where(p => Listed(p) && !there.Contains(p)))
        {
            if (!Directory.Exists(path)) continue;
            var (bytes, _, newest) = ThreadFiles.Walk(path);
            children.Add(new Child(path, bytes, Directory.GetCreationTimeUtc(path), newest));
        }
        return (children, listed is not null);
    }

    static bool Listed(string path) => !Path.GetFileName(path).StartsWith(NotListed, StringComparison.OrdinalIgnoreCase);

    static bool Same(string? a, string b) => a is not null && a.Equals(b, StringComparison.OrdinalIgnoreCase);

    static (string Words, bool Over) End(FolderTerm term, LedgerRoot root, string path, DateTimeOffset now, Func<string, string, bool?>? published)
    {
        switch (term.Kind)
        {
            case TermKind.Permanent:
                return ("permanent", false);
            case TermKind.Date:
                // The day itself is still in.
                var over = DateOnly.FromDateTime(now.LocalDateTime) > term.Date;
                return ($"until {term.Date.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture)}", over);
            case TermKind.Release:
                if (FolderReleases.Tags(term.Version).Count == 0) return ($"until release {term.Version}, which is no version", false);
                if (FolderReleases.Repository(path) is not { } repo) return ($"until release {term.Version}, but it is no checkout of a GitHub repository", false);
                return published?.Invoke(repo, term.Version) switch
                {
                    true => ($"until release {term.Version} of {repo}, which is published", true),
                    false => ($"until release {term.Version} of {repo}", false),
                    null => ($"until release {term.Version} of {repo}; GitHub could not be asked", false),
                };
            case TermKind.KeepLast:
                var newer = FolderKinds.Newer(Path.GetFileName(path), Names(root.Path));
                return ($"the last {term.Count} of its kind are kept" + (newer > 0 ? $", {newer} {(newer == 1 ? "is" : "are")} newer" : ""), newer >= term.Count);
            default:
                return (root.Temp ? "disposable" : "", false);
        }
    }

    static List<string> Names(string root)
    {
        try
        {
            return [.. Directory.EnumerateDirectories(root).Select(d => Path.GetFileName(d))];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }

    /// <summary>Who made what, by path: the guard's owners, which say whose a Temp folder is, with the ledger's project and
    /// date beside them, then the ledger's own. Records made from command fragments name nothing that exists.</summary>
    static Dictionary<string, Maker> Makers(LedgerPlaces places)
    {
        var makers = new Dictionary<string, Maker>(StringComparer.OrdinalIgnoreCase);
        foreach (var (key, value) in Map(places.Records, "folders"))
            if (Full(key) is { } path && value is JsonObject o && Text(o["thread"]) is { } thread)
                makers[path] = new Maker(thread, Text(o["project"]),
                    DateTimeOffset.TryParse(Text(o["at"]), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var at) ? at : null);
        foreach (var (key, value) in Map(places.Owners, "owners"))
            if (Full(key) is { } path && Text(value) is { } owner && makers.GetValueOrDefault(path)?.Thread != owner)
                makers[path] = new Maker(owner, null, null);
        return makers;
    }

    static JsonObject Map(string file, string name)
    {
        try
        {
            return File.Exists(file) && JsonNode.Parse(StageBoard.ReadShared(file)) is JsonObject o && o[name] is JsonObject map ? map : new JsonObject();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return new JsonObject();
        }
    }

    static string? Text(JsonNode? node) => node is JsonValue v && v.TryGetValue<string>(out var text) ? text : null;

    static string? Full(string key)
    {
        try
        {
            return Path.GetFullPath(key);
        }
        catch (Exception e) when (e is ArgumentException or NotSupportedException or PathTooLongException)
        {
            return null;
        }
    }
}

/// <summary>One week's sizes, by path. A root's is null when it was measured but its whole size was not known: its folders
/// can be compared.</summary>
public sealed record SizeWeek(DateTimeOffset At, IReadOnlyDictionary<string, long> Folders, IReadOnlyDictionary<string, long?> Roots);

/// <summary>The sizes of the ledger's folders and roots, taken once a week and kept for eight, so that growth can be shown.</summary>
public static class FolderSizes
{
    public const int Weeks = 8;
    public static readonly TimeSpan Every = TimeSpan.FromDays(7);
    /// <summary>"A week before" for a comparison, some hours short: the sizes are taken when Reframe runs.</summary>
    static readonly TimeSpan WeekBefore = TimeSpan.FromDays(6.5), AtLeast = TimeSpan.FromDays(1);

    /// <summary>The weeks kept, oldest first.</summary>
    public static List<SizeWeek> Load(string file)
    {
        try
        {
            if (!File.Exists(file) || JsonNode.Parse(File.ReadAllText(file))?["weeks"] is not JsonArray weeks) return [];
            return [.. weeks.OfType<JsonObject>().Select(w => new SizeWeek(w["at"]!.GetValue<DateTimeOffset>(),
                Sizes(w["folders"], n => n!.GetValue<long>()), Sizes(w["roots"], n => n?.GetValue<long>()))).OrderBy(w => w.At)];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException or FormatException or NullReferenceException)
        {
            return [];
        }
    }

    static Dictionary<string, T> Sizes<T>(JsonNode? node, Func<JsonNode?, T> read)
    {
        var sizes = new Dictionary<string, T>(StringComparer.OrdinalIgnoreCase);
        foreach (var (path, bytes) in node as JsonObject ?? new JsonObject()) sizes[path] = read(bytes);
        return sizes;
    }

    public static bool Due(IReadOnlyList<SizeWeek> weeks, DateTimeOffset now) => weeks.Count == 0 || now - weeks[^1].At >= Every;

    /// <summary>What to compare with now: the last sizes that are a week old, or, while there are none, the oldest.</summary>
    public static SizeWeek? Before(IReadOnlyList<SizeWeek> weeks, DateTimeOffset now) =>
        weeks.LastOrDefault(w => now - w.At >= WeekBefore) ?? weeks.FirstOrDefault(w => now - w.At >= AtLeast);

    public static void Add(string file, LedgerReport report, DateTimeOffset now)
    {
        static JsonObject Object<T>(IEnumerable<KeyValuePair<string, T>> sizes) => new(sizes.Select(s => KeyValuePair.Create(s.Key, (JsonNode?)JsonValue.Create(s.Value))));
        var week = new SizeWeek(now, report.Folders.ToDictionary(f => f.Path, f => f.Bytes),
            report.Roots.ToDictionary(r => r.Root.Path, r => r.Bytes));
        var array = new JsonArray(Load(file).TakeLast(Weeks - 1).Append(week)
            .Select(w => (JsonNode?)new JsonObject { ["at"] = w.At, ["folders"] = Object(w.Folders), ["roots"] = Object(w.Roots) }).ToArray());
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var temp = file + ".tmp";
        File.WriteAllText(temp, new JsonObject { ["weeks"] = array }.ToJsonString());
        File.Move(temp, file, overwrite: true);
    }
}
