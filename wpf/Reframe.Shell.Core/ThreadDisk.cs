namespace Reframe.Shell.Core;

/// <summary>A thread as the Disk pane measures it.</summary>
/// <param name="Folder">The project folder it works in.</param>
public sealed record DiskThreadInfo(string SessionId, string ClaudeSessionId, string Name, string Lifecycle, string? Provider, string? Folder = null);

/// <summary>Everything one thread takes on disk: its files where Claude Code or agy keep them, its share of the
/// profile's temporary folder and the Temp folders it made.</summary>
public sealed record DiskThread(DiskThreadInfo Thread, IReadOnlyList<ThreadFileGroup> Files, IReadOnlyList<LedgerFolder> Scratch)
{
    public long Bytes => Files.Sum(f => f.Bytes) + Scratch.Sum(s => s.Bytes);
    public long ForgottenBytes => Scratch.Where(s => s.Forgotten).Sum(s => s.Bytes);
    /// <summary>How much smaller Reframe's moves made its transcript (as far as they were recorded).</summary>
    public long SavedBytes => Files.Sum(f => f.Moved?.BytesSaved ?? 0);
}

/// <summary>The Disk pane's numbers: the shell's threads, largest first, and the ledger of the folders threads make.</summary>
public sealed record DiskReport(IReadOnlyList<DiskThread> Threads, LedgerReport Ledger, DateTimeOffset MeasuredAt)
{
    public long Bytes => Threads.Sum(t => t.Bytes);
    public long ForgottenBytes => Ledger.Folders.Where(f => f.Forgotten).Sum(f => f.Bytes);
    public long ExpiredBytes => Ledger.Folders.Where(f => f.State == FolderState.Expired).Sum(f => f.Bytes);
    public long SavedBytes => Threads.Sum(t => t.SavedBytes);
    /// <summary>What sits in the folders of what was moved out of transcripts.</summary>
    public long MovedBytes => Threads.Sum(t => t.Files.Where(ThreadFiles.IsMoved).Sum(f => f.Bytes));
}

/// <summary>Where a thread's files are (read only, nothing is deleted).</summary>
/// <param name="ClaudeHome">Claude Code's home (transcripts, file history, ...); ChatGPT-route threads share it.</param>
/// <param name="AgyHome">agy's home, Gemini threads' conversations.</param>
/// <param name="Runtime">The profile's temporary folder (children's TEMP): Claude Code's per-thread
/// <c>claude\&lt;project&gt;\&lt;thread&gt;</c> folders (background task output, pasted images).</param>
public sealed record DiskPlaces(string ClaudeHome, string AgyHome, string Runtime, LedgerPlaces Ledger);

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

    public static DiskReport Measure(DiskPlaces places, IReadOnlyCollection<DiskThreadInfo> threads, DateTimeOffset now,
        FolderIndex? index = null, Func<string, string, bool?>? published = null)
    {
        var ledger = FolderLedger.Read(places.Ledger, threads, now, index, published);
        var made = ledger.Folders.Where(f => f.Root.Temp && f.ThreadId is not null).ToLookup(f => f.ThreadId!, StringComparer.Ordinal);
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
            return new DiskThread(t, files, [.. made[t.SessionId]]);
        }).Where(t => t.Bytes > 0).OrderByDescending(t => t.Bytes).ToList();
        return new DiskReport(measured, ledger, now);
    }

    /// <summary>Whether a Temp folder looks forgotten: <paramref name="lifecycle"/> null for a deleted thread.</summary>
    public static bool Forgotten(string? lifecycle, DateTime newestUtc, DateTimeOffset now) => lifecycle switch
    {
        null => true,
        "open" => now.UtcDateTime - newestUtc >= OpenUntouched,
        _ => now.UtcDateTime - newestUtc >= EndedUntouched,
    };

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
/// The weekly cleanup round: each thread that made Temp folders untouched for <see cref="Untouched"/>, or folders whose own
/// end has come (<see cref="FolderTerm"/>), is asked, in turn, to consolidate them and remove its litter; those of threads
/// that are gone go to the manager thread, if one is set. A folder nobody is known to have made is only shown.
/// Reframe deletes nothing itself. The last round's time is kept in a small file in the profile.
/// </summary>
public static class TempCleanup
{
    public static readonly TimeSpan Every = TimeSpan.FromDays(7);
    /// <summary>Only folders nobody touched for a week are named.</summary>
    public static readonly TimeSpan Untouched = TimeSpan.FromDays(7);
    public const string Header = "[Reframe weekly cleanup]";
    /// <summary>A file of this name in a folder says what it is for and how long it is wanted (<see cref="FolderTerm"/>),
    /// and keeps it out of the rounds until then; a thread writes it.</summary>
    public const string KeepFile = ".reframe-keep";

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
    public static List<(string ThreadId, string Message)> Round(LedgerReport ledger, IReadOnlySet<string> threads, string? manager, DateTimeOffset now)
    {
        var due = ledger.Folders.Where(f => f.ThreadId is not null && (f.State == FolderState.Expired
            || (f.Root.Temp && f.Term.Kind == TermKind.None && now.UtcDateTime - f.NewestUtc >= Untouched))).ToList();
        var round = due.Where(f => threads.Contains(f.ThreadId!)).GroupBy(f => f.ThreadId!, StringComparer.Ordinal)
            .OrderByDescending(g => g.Sum(f => f.Bytes)).Select(g => (g.Key, Message(g, now, false))).ToList();
        var orphaned = due.Where(f => !threads.Contains(f.ThreadId!)).ToList();
        if (manager is not null && orphaned.Count > 0) round.Add((manager, Message(orphaned, now, true)));
        return round;
    }

    public static string Message(IEnumerable<LedgerFolder> folders, DateTimeOffset now, bool orphaned)
    {
        var list = string.Join("\n", folders.OrderByDescending(f => f.Bytes).Select(f =>
            $"- {f.Path} ({ThreadFiles.Bytes(f.Bytes)}, {(f.State == FolderState.Expired ? "past its end: " + f.End + ", " : "")}{(f.NewestUtc is { } newest ? $"untouched {(int)(now.UtcDateTime - newest).TotalDays} days" : "last write not known")})"));
        var whose = orphaned
            ? "These folders were made by threads that are no longer in Reframe. Nobody has touched them for at least a week, or the end their own file names has come:"
            : "These folders you made have not been touched for at least a week, or the end their own file names has come:";
        return $"{Header} {whose}\n{list}\n"
            + "Consolidate what is still needed into one folder per task and remove the litter that is no longer needed: scratch, "
            + "temporary clones and worktrees, build output, captures, downloads, and old releases or release builds already "
            + "published on GitHub (recoverable from there). Use the transactional-cleanup skill where you have it. Keep "
            + "deliverables, anything still in use and other threads' folders. A folder that must stay can be kept out of future "
            + $"rounds: put a file named {KeepFile} in it that says what the folder is for. Its first line may name an end: "
            + "\"until: 2027-01-31\", \"until: release 1.2.0\" (of the folder's own repository) or \"keep: last 3\" (of the folders whose "
            + "names differ only in a version or date); without one it is permanent. Reply only if something needs the user; "
            + "otherwise finish quietly and go back to what you were doing.";
    }
}
