namespace Reframe.Shell.Core;

/// <summary>The files Reframe keeps for each thread by its id: hook settings (<c>&lt;id&gt;.json</c>, an agy thread's <c>&lt;id&gt;-agy</c>
/// folder, the page gate's <c>&lt;id&gt;-pages.txt</c>) and compaction logs (reframe-host's thread_facts).</summary>
public static class ThreadLeftovers
{
    /// <summary>Removes those of threads that are not among <paramref name="known"/>, untouched for an hour (a thread being created is not
    /// caught); how many.</summary>
    public static int Prune(string folder, IReadOnlySet<string> known, DateTime now)
    {
        if (!Directory.Exists(folder)) return 0;
        var before = now.AddHours(-1);
        var removed = 0;
        try
        {
            foreach (var entry in Directory.EnumerateFileSystemEntries(folder))
            {
                var leaf = Path.GetFileName(entry);
                var id = leaf.EndsWith(".json", StringComparison.OrdinalIgnoreCase) ? leaf[..^5] : leaf.EndsWith("-agy", StringComparison.Ordinal) ? leaf[..^4]
                    : leaf.EndsWith("-skills.md", StringComparison.Ordinal) || leaf.EndsWith("-pages.txt", StringComparison.Ordinal) ? leaf[..^10] : null;
                if (id is null || !Guid.TryParse(id, out _) || known.Contains(id)) continue;
                try
                {
                    if (File.GetLastWriteTimeUtc(entry) > before) continue;
                    if (File.Exists(entry)) File.Delete(entry);
                    else Directory.Delete(entry, recursive: true);
                    removed++;
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        return removed;
    }
}
