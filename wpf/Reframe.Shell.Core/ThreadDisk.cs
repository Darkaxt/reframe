using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>A thread as the Disk pane measures it.</summary>
public sealed record DiskThreadInfo(string SessionId, string ClaudeSessionId, string Name, string Lifecycle, string? Provider);

/// <summary>A Temp folder a thread made (the host's delete guard records its first owner), its size and last write.</summary>
/// <remarks><see cref="Kept"/>: its thread put a <see cref="TempCleanup.KeepFile"/> in it; never forgotten.</remarks>
public sealed record ScratchFolder(string Path, long Bytes, int Files, DateTime NewestUtc, bool Forgotten, bool Kept = false);

/// <summary>Everything one thread takes on disk: its files where Claude Code or agy keep them, its share of the
/// profile's temporary folder and the Temp folders it made.</summary>
public sealed record DiskThread(DiskThreadInfo Thread, IReadOnlyList<ThreadFileGroup> Files, IReadOnlyList<ScratchFolder> Scratch)
{
    public long Bytes => Files.Sum(f => f.Bytes) + Scratch.Sum(s => s.Bytes);
    public long ForgottenBytes => Scratch.Where(s => s.Forgotten).Sum(s => s.Bytes);
    /// <summary>How much smaller Reframe's moves made its transcript (as far as they were recorded).</summary>
    public long SavedBytes => Files.Sum(f => f.Moved?.BytesSaved ?? 0);
}

/// <summary>The Disk pane's numbers: the shell's threads, largest first, and the Temp folders whose thread is gone.</summary>
public sealed record DiskReport(IReadOnlyList<DiskThread> Threads, IReadOnlyList<ScratchFolder> Orphaned, DateTimeOffset MeasuredAt)
{
    public long Bytes => Threads.Sum(t => t.Bytes) + Orphaned.Sum(o => o.Bytes);
    public long ForgottenBytes => Threads.Sum(t => t.ForgottenBytes) + Orphaned.Sum(o => o.Bytes);
    public long SavedBytes => Threads.Sum(t => t.SavedBytes);
    /// <summary>What sits in the folders of what was moved out of transcripts.</summary>
    public long MovedBytes => Threads.Sum(t => t.Files.Where(f => f.Name == ThreadFiles.MovedImages).Sum(f => f.Bytes));
}

/// <summary>Where a thread's files are (read only, nothing is deleted).</summary>
/// <param name="ClaudeHome">Claude Code's home (transcripts, file history, ...); ChatGPT-route threads share it.</param>
/// <param name="AgyHome">agy's home, Gemini threads' conversations.</param>
/// <param name="Runtime">The profile's temporary folder (children's TEMP): Claude Code's per-thread
/// <c>claude\&lt;project&gt;\&lt;thread&gt;</c> folders (background task output, pasted images).</param>
/// <param name="ScratchOwners">The host's <c>scratch-owners.json</c>.</param>
public sealed record DiskPlaces(string ClaudeHome, string AgyHome, string Runtime, string ScratchOwners);

/// <summary>
/// What each thread takes on disk, not only its transcript (<see cref="ThreadFiles"/>): Gemini conversations, Claude
/// Code's temporary folder per thread, and the Temp folders the thread made. A Temp folder is "forgotten" when its
/// thread is deleted, ended and the folder untouched for <see cref="EndedUntouched"/>, or open and the folder untouched
/// for <see cref="OpenUntouched"/>: a hint for the user, never a reason to delete anything.
/// </summary>
public static class ThreadDisk
{
    public static readonly TimeSpan EndedUntouched = TimeSpan.FromDays(3);
    public static readonly TimeSpan OpenUntouched = TimeSpan.FromDays(14);

    public static DiskReport Measure(DiskPlaces places, IReadOnlyCollection<DiskThreadInfo> threads, DateTimeOffset now)
    {
        var owned = ScratchByOwner(places.ScratchOwners);
        var known = threads.Select(t => t.SessionId).ToHashSet(StringComparer.Ordinal);
        var temp = Directories(Path.Combine(places.Runtime, "claude"));
        var measured = threads.Select(t =>
        {
            var files = new List<ThreadFileGroup>();
            if (Safe(t.ClaudeSessionId))
            {
                if (t.Provider == "gemini") files.AddRange(Gemini(places.AgyHome, t.ClaudeSessionId));
                else files.AddRange(ThreadFiles.Measure(places.ClaudeHome, t.ClaudeSessionId));
                foreach (var project in temp) Add(files, "Temporary files", Path.Combine(project, t.ClaudeSessionId));
            }
            var scratch = owned.GetValueOrDefault(t.SessionId, []).Select(p => Scratch(p, t.Lifecycle, now)).OfType<ScratchFolder>().ToList();
            return new DiskThread(t, files, scratch);
        }).Where(t => t.Bytes > 0).OrderByDescending(t => t.Bytes).ToList();
        var orphaned = owned.Where(kv => !known.Contains(kv.Key)).SelectMany(kv => kv.Value)
            .Select(p => Scratch(p, null, now)).OfType<ScratchFolder>().OrderByDescending(s => s.Bytes).ToList();
        return new DiskReport(measured, orphaned, now);
    }

    /// <summary>Whether a Temp folder looks forgotten: <paramref name="lifecycle"/> null for a deleted thread.</summary>
    public static bool Forgotten(string? lifecycle, DateTime newestUtc, DateTimeOffset now) => lifecycle switch
    {
        null => true,
        "open" => now.UtcDateTime - newestUtc >= OpenUntouched,
        _ => now.UtcDateTime - newestUtc >= EndedUntouched,
    };

    static ScratchFolder? Scratch(string path, string? lifecycle, DateTimeOffset now)
    {
        var (bytes, files, newest) = ThreadFiles.Walk(path);
        if (newest == DateTime.MinValue) return null;
        var kept = TempCleanup.Kept(path);
        return new ScratchFolder(path, bytes, files, newest, !kept && Forgotten(lifecycle, newest, now), kept);
    }

    static IEnumerable<ThreadFileGroup> Gemini(string home, string conversationId)
    {
        var files = new List<ThreadFileGroup>();
        Add(files, "Conversation", Path.Combine(home, "brain", conversationId));
        foreach (var suffix in new[] { ".db", ".db-wal", ".db-shm" })
            Add(files, "Conversation database", Path.Combine(home, "conversations", conversationId + suffix));
        // The database and its journal are one entry.
        return files.GroupBy(f => f.Name).Select(g => g.Count() == 1 ? g.First()
            : new ThreadFileGroup(g.Key, g.First().Path, g.Sum(f => f.Bytes), g.Sum(f => f.Files)));
    }

    static void Add(List<ThreadFileGroup> groups, string name, string path)
    {
        var (bytes, files, _) = ThreadFiles.Walk(path);
        if (files > 0) groups.Add(new ThreadFileGroup(name, path, bytes, files));
    }

    /// <summary>The store's existing folders by owning session. Keys the guard stored from command fragments
    /// (<c>d:/temp/$(ls</c>, <c>2&gt;</c>) do not exist and drop out; a Temp root itself is never a scratch folder.</summary>
    public static Dictionary<string, List<string>> ScratchByOwner(string store)
    {
        var owners = new Dictionary<string, List<string>>(StringComparer.Ordinal);
        JsonObject? map;
        try
        {
            map = JsonNode.Parse(File.ReadAllText(store))?["owners"] as JsonObject;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Text.Json.JsonException)
        {
            return owners;
        }
        if (map is null) return owners;
        foreach (var (key, value) in map)
        {
            if (value?.GetValueKind() != System.Text.Json.JsonValueKind.String) continue;
            string path;
            try
            {
                path = Path.GetFullPath(key);
            }
            catch (Exception e) when (e is ArgumentException or NotSupportedException or PathTooLongException)
            {
                continue;
            }
            if (Path.GetDirectoryName(path) is not { } parent || Path.GetDirectoryName(parent) is null) continue;
            if (!Directory.Exists(path) && !File.Exists(path)) continue;
            var owner = value.GetValue<string>();
            if (!owners.TryGetValue(owner, out var list)) owners[owner] = list = [];
            list.Add(path);
        }
        return owners;
    }

    static bool Safe(string id) => !string.IsNullOrEmpty(id) && id.IndexOfAny(['/', '\\', '.', ':']) < 0;

    static string[] Directories(string path)
    {
        try
        {
            return Directory.GetDirectories(path);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }
}

/// <summary>
/// The weekly Temp cleanup round: each thread that made Temp folders untouched for <see cref="Untouched"/> is asked, in
/// turn, to consolidate them and remove its litter; folders whose thread is gone go to the manager thread, if one is set.
/// Reframe deletes nothing itself. The last round's time is kept in a small file in the profile.
/// </summary>
public static class TempCleanup
{
    public static readonly TimeSpan Every = TimeSpan.FromDays(7);
    /// <summary>Only folders nobody touched for a week are named.</summary>
    public static readonly TimeSpan Untouched = TimeSpan.FromDays(7);
    public const string Header = "[Reframe weekly cleanup]";
    /// <summary>A file of this name in a folder keeps it out of the rounds (and the Disk pane's forgotten list); a
    /// thread writes it, one line saying why.</summary>
    public const string KeepFile = ".reframe-keep";

    public static bool Kept(string folder) => File.Exists(Path.Combine(folder, KeepFile));

    /// <summary>Whether a round is due. The first time (no file yet) starts the clock instead: the first round comes a
    /// week later (the Disk pane can ask at once).</summary>
    public static bool Due(string file, DateTimeOffset now)
    {
        if (Last(file) is { } last) return now - last >= Every;
        Ran(file, now);
        return false;
    }

    public static DateTimeOffset? Last(string file)
    {
        try
        {
            return DateTimeOffset.TryParse(File.ReadAllText(file).Trim(), System.Globalization.CultureInfo.InvariantCulture, System.Globalization.DateTimeStyles.None, out var at) ? at : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    public static void Ran(string file, DateTimeOffset at)
    {
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(file)!);
            File.WriteAllText(file, at.ToString("O", System.Globalization.CultureInfo.InvariantCulture));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
        }
    }

    /// <summary>Who is asked and what: thread id → message, the threads with the most to tidy first. The folders of
    /// threads no longer in <paramref name="threads"/> go to <paramref name="manager"/> (if set) in one more message.</summary>
    public static List<(string ThreadId, string Message)> Round(string store, IReadOnlySet<string> threads, string? manager, DateTimeOffset now)
    {
        var stale = new List<(string Owner, List<ScratchFolder> Folders)>();
        var orphaned = new List<ScratchFolder>();
        foreach (var (owner, paths) in ThreadDisk.ScratchByOwner(store))
        {
            var folders = paths.Where(p => !Kept(p)).Select(p => (Path: p, Walk: ThreadFiles.Walk(p)))
                .Where(f => f.Walk.NewestUtc != DateTime.MinValue && now.UtcDateTime - f.Walk.NewestUtc >= Untouched)
                .Select(f => new ScratchFolder(f.Path, f.Walk.Bytes, f.Walk.Files, f.Walk.NewestUtc, true)).ToList();
            if (folders.Count == 0) continue;
            if (threads.Contains(owner)) stale.Add((owner, folders));
            else orphaned.AddRange(folders);
        }
        var round = stale.OrderByDescending(s => s.Folders.Sum(f => f.Bytes)).Select(s => (s.Owner, Message(s.Folders, now, false))).ToList();
        if (manager is not null && orphaned.Count > 0) round.Add((manager, Message(orphaned, now, true)));
        return round;
    }

    public static string Message(IEnumerable<ScratchFolder> folders, DateTimeOffset now, bool orphaned)
    {
        var list = string.Join("\n", folders.OrderByDescending(f => f.Bytes).Select(f =>
            $"- {f.Path} ({ThreadFiles.Bytes(f.Bytes)}, untouched {(int)(now.UtcDateTime - f.NewestUtc).TotalDays} days)"));
        var whose = orphaned
            ? "These Temp folders were made by threads that are no longer in Reframe, and nobody has touched them for at least a week:"
            : "These Temp folders you made have not been touched for at least a week:";
        return $"{Header} {whose}\n{list}\n"
            + "Consolidate what is still needed into one folder per task and remove the litter that is no longer needed: scratch, "
            + "temporary clones and worktrees, build output, captures, downloads, and old releases or release builds already "
            + "published on GitHub (recoverable from there). Use the transactional-cleanup skill where you have it. Keep "
            + "deliverables, anything still in use and other threads' folders. A folder that must stay as it is can be kept out "
            + $"of future rounds: put a file named {KeepFile} in it, one line saying why. Reply only if something needs the user; "
            + "otherwise finish quietly and go back to what you were doing.";
    }
}
