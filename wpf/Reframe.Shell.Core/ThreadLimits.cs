using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>How far open_thread may go: a thread opened by a thread opened by a thread... stops at <see cref="MaxDepth"/>
/// levels below the user's own thread, and one thread runs at most <see cref="MaxRunning"/> threads it opened at a time.
/// Without them a delegation can fan out or recurse unseen, each thread costing quota.</summary>
public static class ThreadLimits
{
    public const int MaxDepth = 3;
    public const int MaxRunning = 6;
    public const int MaxWorkers = 3;

    /// <summary>How many openers stand above the thread: 0 for one the user started, or one at the sidebar's top level.</summary>
    public static int Depth(string sessionId, IReadOnlyDictionary<string, SessionRecord> sessions)
    {
        var depth = 0;
        var seen = new HashSet<string>(StringComparer.Ordinal) { sessionId };
        for (var id = sessionId; sessions.TryGetValue(id, out var record) && SidebarDrop.ShownParent(record, sessions) is not null
             && record.OpenedBy is { Length: > 0 } up && seen.Add(up) && sessions.ContainsKey(up); id = up)
            depth++;
        return depth;
    }

    /// <summary>Why <paramref name="openerId"/> may not open another thread now, or null.</summary>
    public static string? Refusal(string openerId, IReadOnlyDictionary<string, SessionRecord> sessions, Func<string, bool> runs)
    {
        if (Depth(openerId, sessions) + 1 > MaxDepth)
            return $"it would be {MaxDepth + 1} levels of threads opening threads (at most {MaxDepth}). Ask the thread that opened you to hand it out";
        var running = sessions.Values.Count(r => r.OpenedBy == openerId && runs(r.Id));
        if (running >= MaxRunning)
            return $"you already run {running} threads you opened (at most {MaxRunning} at a time). Wait for one to report, or close the ones whose work is done with close_thread";
        return null;
    }

    /// <summary>For the thread that asked for it: its new thread is not there.</summary>
    public static string NotOpened(bool worker, string? name, string why) => $"[Reframe: {(worker ? "request_worker" : "open_thread")}: \"{name}\" was not opened: {why}.]";

    /// <summary>For the thread that asked for it: its new thread is there, and does not run.</summary>
    public static string NotStarted(bool worker, string? name, string why) =>
        $"[Reframe: {(worker ? "request_worker" : "open_thread")}: \"{name}\" was made, but it did not start: {why}. It has not got its prompt. Reframe does not start it again by itself.]";

    /// <summary>For the thread that asked for it: its start was sent, and it is not known whether it runs (#1026).</summary>
    public static string NotConfirmed(bool worker, string? name, string why) =>
        $"[Reframe: {(worker ? "request_worker" : "open_thread")}: \"{name}\" was made, but {why}. It may run and have its prompt: look at it with read_thread before you open another.]";

    /// <summary>Why <paramref name="parentId"/> may not have another worker now (request_worker), or null: at most
    /// <see cref="MaxWorkers"/> of those listed under it work at a time, with <paramref name="starting"/> (ids) still being
    /// opened, each counted once also when it runs already. One that has stopped and waits for review does not count.</summary>
    public static string? WorkerRefusal(string parentId, IReadOnlyDictionary<string, SessionRecord> sessions, Func<SessionRecord, bool> works, IReadOnlyCollection<string> starting)
    {
        var working = sessions.Values.Where(r => r.Role == "worker" && SidebarDrop.ShownParent(r, sessions) == parentId && !starting.Contains(r.Id) && works(r)).ToList();
        var count = working.Count + starting.Count;
        if (count < MaxWorkers) return null;
        var names = string.Join(", ", working.Select(r => $"\"{StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd)}\""));
        return $"{count} of your workers work already (at most {MaxWorkers} at a time{(names == "" ? "" : ": " + names)}). Wait for one to report";
    }
}

/// <summary>Who else works in a repository: the git repositories a new thread's prompt names, against those the other busy
/// threads edited lately (their transcripts' Edit and Write calls). Advice for the opener only: two threads editing one
/// working tree overwrite each other's changes unless they keep to separate branches, worktrees or files.</summary>
public static class RepoOverlap
{
    static readonly Regex AbsolutePath = new(@"(?<![\w])[A-Za-z]:[\\/][^\s""'`<>|*?]+", RegexOptions.Compiled);
    static readonly HashSet<string> EditTools = new(StringComparer.Ordinal) { "Edit", "Write", "MultiEdit", "NotebookEdit" };

    /// <summary>The absolute Windows paths in a text.</summary>
    public static IEnumerable<string> PathsIn(string text) =>
        AbsolutePath.Matches(text).Select(m => m.Value.TrimEnd('.', ',', ';', ':', ')', ']', '}'));

    /// <summary>The working tree a path lies in (the folder holding .git), or null.</summary>
    public static string? GitRoot(string path)
    {
        try
        {
            var folder = Directory.Exists(path) ? path : Path.GetDirectoryName(path);
            for (var depth = 0; folder is { Length: > 0 } && depth < 40; depth++, folder = Path.GetDirectoryName(folder))
            {
                if (!Directory.Exists(folder)) continue;
                var git = Path.Combine(folder, ".git");
                if (Directory.Exists(git) || File.Exists(git)) return Path.GetFullPath(folder).TrimEnd('\\', '/');
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
        {
        }
        return null;
    }

    /// <summary>The files a Claude Code transcript's Edit, Write, MultiEdit and NotebookEdit calls changed.</summary>
    public static IEnumerable<string> EditedFiles(IEnumerable<string> transcriptLines)
    {
        foreach (var line in transcriptLines)
        {
            if (!line.Contains("\"tool_use\"", StringComparison.Ordinal)) continue;
            List<string> found = [];
            try
            {
                using var doc = JsonDocument.Parse(line);
                if (doc.RootElement.ValueKind != JsonValueKind.Object || !doc.RootElement.TryGetProperty("message", out var message)
                    || message.ValueKind != JsonValueKind.Object || !message.TryGetProperty("content", out var content)
                    || content.ValueKind != JsonValueKind.Array) continue;
                foreach (var block in content.EnumerateArray())
                {
                    if (block.ValueKind != JsonValueKind.Object || !block.TryGetProperty("name", out var name) || name.ValueKind != JsonValueKind.String
                        || !EditTools.Contains(name.GetString()!) || !block.TryGetProperty("input", out var input) || input.ValueKind != JsonValueKind.Object) continue;
                    foreach (var key in new[] { "file_path", "notebook_path" })
                        if (input.TryGetProperty(key, out var file) && file.ValueKind == JsonValueKind.String && file.GetString() is { Length: > 0 } path)
                            found.Add(path);
                }
            }
            catch (JsonException)
            {
            }
            foreach (var path in found) yield return path;
        }
    }

    /// <summary>The whole lines in the last <paramref name="bytes"/> of a transcript (its latest work), or none.</summary>
    public static string[] TailLines(string? file, int bytes = 512 * 1024)
    {
        if (file is null) return [];
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var start = Math.Max(0, stream.Length - bytes);
            stream.Seek(start, SeekOrigin.Begin);
            var lines = new StreamReader(stream).ReadToEnd().Split('\n');
            // The first line read from the middle of the file is a part of one.
            return start > 0 ? lines[1..] : lines;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }

    /// <summary>The other threads that edited a working tree the new thread's prompt names: (thread name, working tree).</summary>
    public static List<(string Thread, string Repo)> Overlaps(string prompt, IEnumerable<(string Thread, IEnumerable<string> Edited)> busy,
        Func<string, string?>? gitRoot = null)
    {
        gitRoot ??= GitRoot;
        var cache = new Dictionary<string, string?>(StringComparer.OrdinalIgnoreCase);
        string? Root(string path) => cache.TryGetValue(path, out var known) ? known : cache[path] = gitRoot(path);
        var named = PathsIn(prompt).Select(Root).OfType<string>().ToHashSet(StringComparer.OrdinalIgnoreCase);
        var result = new List<(string, string)>();
        if (named.Count == 0) return result;
        foreach (var (thread, edited) in busy)
            foreach (var repo in edited.Select(Root).OfType<string>().Distinct(StringComparer.OrdinalIgnoreCase))
                if (named.Contains(repo)) result.Add((thread, repo));
        return result;
    }

    public static string Advice(string threadName, IReadOnlyList<(string Thread, string Repo)> overlaps) =>
        $"[Reframe: open_thread: \"{threadName}\" will work in {string.Join(", ", overlaps.Select(o => o.Repo).Distinct(StringComparer.OrdinalIgnoreCase))}, where "
        + string.Join(", ", overlaps.Select(o => o.Thread).Distinct(StringComparer.Ordinal).Select(t => $"\"{t}\""))
        + " is busy editing too. Two threads in one working tree overwrite each other's changes: give it a branch or worktree of its own, or files the others do not touch.]";
}
