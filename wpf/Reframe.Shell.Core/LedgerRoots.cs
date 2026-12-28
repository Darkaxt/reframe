using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>A folder whose direct children the ledger lists. What is in a Temp root is disposable unless it says otherwise.</summary>
public sealed record LedgerRoot(string Path, bool Temp);

/// <summary>The folder ledger's roots: the Temp roots, which the host's delete guard also protects, and the folders added
/// in Settings, for which it only records who makes a folder there (it reads them from <see cref="File"/>).</summary>
public static class LedgerRoots
{
    /// <summary>The host's file (reframe-host, deleteguard/ledger.rs), in its folder.</summary>
    public const string File = "ledger-roots.json";
    public const int Max = 20;

    /// <summary>As the delete guard's (deleteguard.rs, Roots::standard).</summary>
    static readonly string[] Temp = [@"D:\Temp", @"E:\Temp"];

    /// <summary>The folders of a user's own that hold everything else of theirs.</summary>
    static readonly string[] Personal = ["AppData", "Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos", "OneDrive"];

    public static List<LedgerRoot> All(IEnumerable<string>? added) =>
        [.. Temp.Select(t => new LedgerRoot(t, true)), .. Clean(added).Select(a => new LedgerRoot(a, false))];

    /// <summary>The added folders that may be roots, each once, as full paths.</summary>
    public static List<string> Clean(IEnumerable<string>? added)
    {
        var result = new List<string>();
        foreach (var path in added ?? [])
            if (result.Count < Max && Refusal(path, result) is null) result.Add(Full(path)!);
        return result;
    }

    /// <summary>Why <paramref name="path"/> cannot be added to the roots there are, or null when it can.</summary>
    public static string? Refusal(string path, IEnumerable<string> added)
    {
        if (Full(path) is not { } full) return "Choose a folder on one of this computer's drives.";
        if (Path.GetDirectoryName(full) is null) return "A whole drive cannot be added. Choose a folder on it.";
        foreach (var system in new[]
                 {
                     Environment.SpecialFolder.Windows, Environment.SpecialFolder.ProgramFiles, Environment.SpecialFolder.ProgramFilesX86,
                     Environment.SpecialFolder.CommonApplicationData,
                 }.Select(Environment.GetFolderPath).Where(f => f.Length > 0))
            if (Within(full, system)) return "The Windows and program folders cannot be added.";
        if (UserFolder(full)) return "Your user folder and the standard folders in it cannot be added. Choose a folder inside one of them.";
        foreach (var root in Temp.Concat(added))
        {
            if (Within(full, root)) return $"{root} is in the list already and covers it.";
            if (Within(root, full)) return $"It contains {root}, which is in the list already.";
        }
        return null;
    }

    static bool UserFolder(string full)
    {
        var profile = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
        if (Path.GetDirectoryName(profile) is not { } users) return false;
        // Where Windows has moved them to, too.
        foreach (var known in new[]
                 {
                     Environment.SpecialFolder.MyDocuments, Environment.SpecialFolder.DesktopDirectory, Environment.SpecialFolder.MyMusic,
                     Environment.SpecialFolder.MyPictures, Environment.SpecialFolder.MyVideos,
                 })
            if (Same(full, Environment.GetFolderPath(known))) return true;
        if (!Within(full, users)) return false;
        var below = Path.GetRelativePath(users, full).Split(Path.DirectorySeparatorChar);
        return below.Length switch
        {
            1 => true, // C:\Users, or one user's folder
            _ when below[1].Equals("AppData", StringComparison.OrdinalIgnoreCase) || below[1].StartsWith('.') => true,
            2 => Personal.Any(p => below[1].StartsWith(p, StringComparison.OrdinalIgnoreCase)),
            _ => false,
        };
    }

    /// <summary>A full path on a drive (not a share, nor WSL's), without a slash at its end; null for anything else.</summary>
    static string? Full(string path)
    {
        try
        {
            if (!Path.IsPathFullyQualified(path)) return null;
            var full = Path.TrimEndingDirectorySeparator(Path.GetFullPath(path));
            return full.Length > 2 && full[1] == ':' ? full : null;
        }
        catch (Exception e) when (e is ArgumentException or NotSupportedException or PathTooLongException)
        {
            return null;
        }
    }

    static bool Same(string a, string b) => a.Equals(Path.TrimEndingDirectorySeparator(b), StringComparison.OrdinalIgnoreCase);

    static bool Within(string path, string folder) =>
        Same(path, folder) || path.StartsWith(Path.TrimEndingDirectorySeparator(folder) + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase);

    /// <summary>Tells the host which folders were added; it reads the file again when it changes.</summary>
    public static void Write(string hostDir, IEnumerable<string>? added)
    {
        var file = Path.Combine(hostDir, File);
        var text = new JsonObject { ["roots"] = new JsonArray(Clean(added).Select(a => (JsonNode?)a).ToArray()) }.ToJsonString();
        if (System.IO.File.Exists(file) && System.IO.File.ReadAllText(file) == text) return;
        Directory.CreateDirectory(hostDir);
        var temp = file + ".tmp";
        System.IO.File.WriteAllText(temp, text);
        System.IO.File.Move(temp, file, overwrite: true);
    }
}
