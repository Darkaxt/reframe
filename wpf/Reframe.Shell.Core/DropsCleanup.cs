using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>The clean-up of the files Reframe saved for sessions (<see cref="Drops"/>): each goes once it was not used for
/// <see cref="KeepFor"/>. What a message of yours that is not sent still needs is marked as used first, and without that nothing goes.</summary>
public static partial class DropsCleanup
{
    /// <summary>Long, as a thread can be sent back to a picture by its path.</summary>
    public static readonly TimeSpan KeepFor = TimeSpan.FromDays(30);

    // As a path has it on Windows or in WSL, and as JSON writes it.
    [GeneratedRegex(@"\breframe-drops[\\/]+([A-Za-z0-9-]+)", RegexOptions.IgnoreCase)] private static partial Regex Drop();
    // Claude Code and agy collapse pasted text into a placeholder (e.g. "[Pasted text #3 +2 lines]" or "[Pasted text #1 3000 chars]").
    [GeneratedRegex(@"\[Pasted\s*text\s*#\d+(?:\s*(?:\+\d+\s*lines?|\d+\s*chars))?\]", RegexOptions.IgnoreCase)] private static partial Regex PastePlaceholder();

    /// <summary>True when a running thread's terminal prompt holds a draft that cannot be read in full (a paste
    /// placeholder, cropped lines, or text put away with Ctrl+S): nothing is deleted in that cleanup round (#931).</summary>
    public static bool ScreenDraftUnread(string snapshot, int rows, bool gemini = false)
    {
        var look = ClientScreen.Of(snapshot, rows, gemini);
        if (look.At == Standing.Cropped || look.Stashed) return true;
        if (PastePlaceholder().IsMatch(look.Text)) return true;
        if (PromptScreen.TextOf(snapshot, rows) is { Length: > 0 } prompt && PastePlaceholder().IsMatch(prompt)) return true;
        return false;
    }

    /// <param name="unsent">The messages not sent yet, as texts that name their files.</param>
    /// <param name="drafts">The folder of the kept drafts: one that could not be read into a box needs its files too.</param>
    /// <param name="clean">Removes from the folder what is older; how much, or null when it cannot be asked.</param>
    /// <returns>How much was removed; null when nothing was tried.</returns>
    public static async Task<int?> RunAsync(IReadOnlyList<string> unsent, string drafts, Func<string, TimeSpan, Task<int?>> clean, string? root = null, DateTime? now = null)
    {
        var dir = root ?? Drops.Dir;
        return await Task.Run(() => Mark(unsent.Concat(Kept(drafts)), dir, now ?? DateTime.UtcNow)) ? await clean(dir, KeepFor) : null;
    }

    static IEnumerable<string> Kept(string drafts) => Directory.Exists(drafts) ? Directory.EnumerateFiles(drafts).Select(File.ReadAllText) : [];

    static bool Mark(IEnumerable<string> texts, string dir, DateTime now)
    {
        try
        {
            var names = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            foreach (var text in texts)
            {
                foreach (Match m in Drop().Matches(text)) names.Add(m.Groups[1].Value);
                if (LongMessages.PointerPath(text) is { } pointer && File.Exists(pointer))
                {
                    try
                    {
                        foreach (Match m in Drop().Matches(File.ReadAllText(pointer))) names.Add(m.Groups[1].Value);
                    }
                    catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException) { }
                }
            }
            foreach (var name in names)
                if (Directory.Exists(Path.Combine(dir, name))) Directory.SetLastWriteTimeUtc(Path.Combine(dir, name), now);
            return true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Not all of them are marked: another time.
            return false;
        }
    }
}
