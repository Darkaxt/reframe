using System.Collections.Concurrent;
using System.Globalization;
using System.Numerics;
using System.Text;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

public enum TermKind { None, Permanent, Date, Release, KeepLast }

/// <summary>What a folder says about itself in its <see cref="TempCleanup.KeepFile"/>: what it is for and how long it is
/// wanted. The first line may be <c>until: 2027-01-31</c>, <c>until: release 1.2.0</c> or <c>keep: last 3</c>; the rest is
/// the purpose. Without such a line the folder is permanent; without a file it says nothing (<see cref="TermKind.None"/>).</summary>
public sealed partial record FolderTerm(TermKind Kind, string Purpose, DateOnly Date = default, string Version = "", int Count = 0)
{
    public static readonly FolderTerm None = new(TermKind.None, "");
    const int ReadChars = 4096, PurposeChars = 300;

    public static FolderTerm Read(string folder)
    {
        try
        {
            using var reader = new StreamReader(Path.Combine(folder, TempCleanup.KeepFile));
            var buffer = new char[ReadChars];
            return Parse(new string(buffer, 0, reader.ReadBlock(buffer)));
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return None;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // It is there: kept, as nothing else is known.
            return new FolderTerm(TermKind.Permanent, "");
        }
    }

    public static FolderTerm Parse(string text)
    {
        var lines = text.Split('\n', 2);
        var first = lines[0].Trim();
        var rest = lines.Length > 1 ? lines[1] : "";
        if (DateLine().Match(first) is { Success: true } d
            && DateOnly.TryParseExact(d.Groups[1].Value, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var date))
            return new FolderTerm(TermKind.Date, Said(d.Groups[2].Value, rest), Date: date);
        if (ReleaseLine().Match(first) is { Success: true } r) return new FolderTerm(TermKind.Release, Said(r.Groups[2].Value, rest), Version: r.Groups[1].Value);
        if (KeepLine().Match(first) is { Success: true } k && int.TryParse(k.Groups[1].Value, out var count) && count > 0)
            return new FolderTerm(TermKind.KeepLast, Said(k.Groups[2].Value, rest), Count: count);
        // A line that is none of these, a mistyped one included: kept, and shown as it was written.
        return new FolderTerm(TermKind.Permanent, Said(first, rest));
    }

    static string Said(string first, string rest)
    {
        var said = Spaces().Replace(first.TrimStart(' ', '\t', ',', ';', '-', '.') + " " + rest, " ").Trim();
        return said.Length > PurposeChars ? said[..PurposeChars].TrimEnd() + "…" : said;
    }

    [GeneratedRegex(@"^until:\s*(\d{4}-\d{2}-\d{2})(?!\S)(.*)$", RegexOptions.IgnoreCase)]
    private static partial Regex DateLine();
    [GeneratedRegex(@"^until:\s*release\s+(\S+)(.*)$", RegexOptions.IgnoreCase)]
    private static partial Regex ReleaseLine();
    [GeneratedRegex(@"^keep:\s*last\s+(\d{1,4})(?!\S)(.*)$", RegexOptions.IgnoreCase)]
    private static partial Regex KeepLine();
    [GeneratedRegex(@"\s+")]
    private static partial Regex Spaces();
}

/// <summary>Folders of one kind: their names differ only in a version or date (<c>app-1.9.0</c>, <c>app-1.10.0</c>).</summary>
public static partial class FolderKinds
{
    /// <summary>A number of its own, not a letter's (<c>x264</c>, <c>rc2</c>), with its further parts.</summary>
    [GeneratedRegex(@"(?<![A-Za-z0-9])[vV]?\d+(?:[._\-T]\d+)*Z?(?![A-Za-z0-9])")]
    private static partial Regex Number();
    [GeneratedRegex(@"\d+")]
    private static partial Regex Digits();

    /// <summary>How many of <paramref name="names"/> are of <paramref name="name"/>'s kind and newer: a higher version or date.</summary>
    public static int Newer(string name, IEnumerable<string> names)
    {
        var kind = Kind(name);
        var own = Parts(name);
        return names.Count(n => Kind(n) == kind && Compare(Parts(n), own) > 0);
    }

    static string Kind(string name) => Number().Replace(name, "#").ToLowerInvariant();

    static List<BigInteger> Parts(string name) =>
        [.. Number().Matches(name).SelectMany(m => Digits().Matches(m.Value)).Select(d => BigInteger.Parse(d.Value, CultureInfo.InvariantCulture))];

    static int Compare(List<BigInteger> a, List<BigInteger> b)
    {
        for (var i = 0; i < Math.Min(a.Count, b.Count); i++)
            if (a[i].CompareTo(b[i]) is not 0 and var c) return c;
        return a.Count.CompareTo(b.Count);
    }
}

/// <summary>Whether a release is published in the GitHub repository a folder is a checkout of.</summary>
public static partial class FolderReleases
{
    static readonly TimeSpan Limit = TimeSpan.FromSeconds(20), AskAgain = TimeSpan.FromHours(1);
    static readonly ConcurrentDictionary<string, (bool Published, DateTimeOffset At)> Known = new(StringComparer.OrdinalIgnoreCase);

    /// <summary>Asks GitHub through gh; null when it cannot be asked.</summary>
    public static bool? Published(string repo, string version)
    {
        var key = repo + "@" + version;
        if (Known.TryGetValue(key, out var known) && (known.Published || DateTimeOffset.UtcNow - known.At < AskAgain)) return known.Published;
        var bare = version.TrimStart('v', 'V');
        foreach (var tag in new[] { "v" + bare, bare })
        {
            // A draft has no tag to be found by: only published releases answer.
            var answer = ToolProcess.RunAsync("gh", ["api", $"repos/{repo}/releases/tags/{Uri.EscapeDataString(tag)}", "--silent"], Limit).GetAwaiter().GetResult();
            if (answer.ExitCode == 0)
            {
                Known[key] = (true, DateTimeOffset.UtcNow);
                return true;
            }
            if (!answer.Error.Contains("HTTP 404", StringComparison.Ordinal)) return null;
        }
        Known[key] = (false, DateTimeOffset.UtcNow);
        return false;
    }

    /// <summary>The <c>owner/name</c> on GitHub of the checkout (or linked worktree) <paramref name="folder"/>'s origin, or null.</summary>
    public static string? Repository(string folder)
    {
        try
        {
            var git = Path.Combine(folder, ".git");
            if (File.Exists(git))
            {
                var link = File.ReadAllText(git).Trim();
                if (!link.StartsWith("gitdir:", StringComparison.Ordinal)) return null;
                git = Path.GetFullPath(link["gitdir:".Length..].Trim(), folder);
                var common = Path.Combine(git, "commondir");
                if (File.Exists(common)) git = Path.GetFullPath(File.ReadAllText(common).Trim(), git);
            }
            var origin = false;
            foreach (var raw in File.ReadLines(Path.Combine(git, "config"), Encoding.UTF8))
            {
                var line = raw.Trim();
                if (line.StartsWith('[')) origin = line.Equals("[remote \"origin\"]", StringComparison.OrdinalIgnoreCase);
                else if (origin && GitHubUrl().Match(line) is { Success: true } m)
                {
                    var repo = m.Groups[1].Value + "/" + m.Groups[2].Value;
                    return StageBoard.IsValidRepo(repo) ? repo : null;
                }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
        {
        }
        return null;
    }

    [GeneratedRegex(@"^url\s*=.*github\.com[:/]([^/\s]+)/([^/\s]+?)(?:\.git)?/?$", RegexOptions.IgnoreCase)]
    private static partial Regex GitHubUrl();
}
