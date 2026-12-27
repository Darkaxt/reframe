using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

public enum PathKind { None, Web, Local, Network, Device, Wsl }

/// <summary>Where a link or a path in a message leads, told by its text alone: nothing is looked up. Only a Local one may be
/// read or opened, and only a click opens it.</summary>
/// <param name="Path">The full Windows path of a Local one, else the text as written.</param>
public sealed partial record LocalFile(PathKind Kind, string Path, int? Line = null)
{
    [GeneratedRegex(@"(?::(\d+)(?:[:-]\d+)?|#L(\d+)(?:-L?\d+)?)$")] private static partial Regex Place();
    [GeneratedRegex(@"^(?:CON|PRN|AUX|NUL|COM\d|LPT\d|CONIN\$|CONOUT\$)$", RegexOptions.IgnoreCase)] private static partial Regex DeviceName();
    [GeneratedRegex(@"^[a-z][a-z0-9+.-]+:", RegexOptions.IgnoreCase)] private static partial Regex Scheme();
    [GeneratedRegex(@"\.[A-Za-z][A-Za-z0-9]{0,9}$")] private static partial Regex Extension();

    [GeneratedRegex(@"""([A-Za-z]:[\\/][^""\n]+)""|(?<![\w/\\])([A-Za-z]:[\\/][^\s""'<>|*?`]+)")] private static partial Regex Written();

    /// <summary>The whole Windows paths written in a text, with the quotes around those that have them.</summary>
    public static IEnumerable<(int Start, int Length, string Path)> In(string text)
    {
        foreach (Match m in Written().Matches(text))
        {
            if (m.Groups[1].Success)
            {
                yield return (m.Index, m.Length, m.Groups[1].Value);
                continue;
            }
            // The sentence's own marks after it are not the path's.
            var path = m.Value.TrimEnd('.', ',', ';', ':', ')', ']', '!');
            if (path.Length > 3) yield return (m.Index, path.Length, path);
        }
    }

    /// <summary>What Windows shows or edits, and never runs.</summary>
    static readonly HashSet<string> Opened = new(StringComparer.OrdinalIgnoreCase)
    {
        ".txt", ".md", ".markdown", ".log", ".json", ".jsonl", ".yaml", ".yml", ".toml", ".xml", ".csv", ".tsv", ".ini", ".cfg", ".conf", ".editorconfig",
        ".gitignore", ".gitattributes", ".html", ".htm", ".css", ".scss", ".less", ".ts", ".tsx", ".jsx", ".vue", ".svelte", ".c", ".h", ".cc", ".cpp", ".hpp",
        ".cs", ".xaml", ".csproj", ".props", ".targets", ".sln", ".rs", ".go", ".java", ".kt", ".kts", ".swift", ".m", ".sql", ".proto", ".graphql", ".diff", ".patch",
        ".lock", ".tex", ".pdf", ".doc", ".docx", ".odt", ".rtf", ".xls", ".xlsx", ".ods", ".ppt", ".pptx", ".odp", ".epub",
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico", ".tif", ".tiff", ".svg", ".heic", ".avif",
        ".mp3", ".wav", ".flac", ".ogg", ".m4a", ".aac", ".mp4", ".mkv", ".webm", ".mov", ".avi",
    };
    static readonly HashSet<string> Pictures = new(StringComparer.OrdinalIgnoreCase) { ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico", ".tif", ".tiff" };

    /// <summary>Whether a click may open it in its own program; anything else is shown in its folder.</summary>
    public static bool Opens(string path) => Opened.Contains(System.IO.Path.GetExtension(path));

    public static bool IsPicture(string path) => Pictures.Contains(System.IO.Path.GetExtension(path));

    /// <summary>Whether inline code may be a path worth looking for.</summary>
    public static bool LooksLikePath(string text) =>
        text.Length is > 2 and < 400 && text.IndexOfAny(['\n', '*', '?', '"', '<', '>', '|', '=', ';', '$', '{']) < 0 && !text.Contains("://")
        && (text.IndexOfAny(['/', '\\']) >= 0 || !text.Contains(' ') && Extension().IsMatch(Place().Replace(text, "")))
        && (!text.Contains(' ') || text.Length > 3 && text[1] == ':' && text[2] is '/' or '\\');

    /// <summary>Sorts a link's target or a path. <paramref name="folder"/> is the thread's, where relative ones start.</summary>
    public static LocalFile Of(string target, string? folder)
    {
        var text = target.Trim().Trim('"');
        if (text.Length == 0 || text.IndexOfAny(['\n', '\r', '\0']) >= 0) return new(PathKind.None, target);
        if (text.StartsWith("http://", StringComparison.OrdinalIgnoreCase) || text.StartsWith("https://", StringComparison.OrdinalIgnoreCase)) return new(PathKind.Web, text);
        if (text.StartsWith("file:", StringComparison.OrdinalIgnoreCase))
        {
            var rest = Uri.UnescapeDataString(text[5..]);
            // file:///C:/x is a path here, file://server/x is not.
            text = rest.StartsWith("///", StringComparison.Ordinal) ? rest[3..] : rest;
            if (text.StartsWith("localhost/", StringComparison.OrdinalIgnoreCase)) text = text[10..];
        }
        int? line = null;
        if (Place().Match(text) is { Success: true } place)
        {
            line = int.TryParse(place.Groups[1].Success ? place.Groups[1].Value : place.Groups[2].Value, out var n) ? n : null;
            text = text[..place.Index];
        }
        var path = text.Replace('/', '\\');
        if (path.StartsWith(@"\\", StringComparison.Ordinal))
            return new(path.StartsWith(@"\\.\", StringComparison.Ordinal) || path.StartsWith(@"\\?\", StringComparison.Ordinal) ? PathKind.Device
                : path.StartsWith(@"\\wsl$\", StringComparison.OrdinalIgnoreCase) || path.StartsWith(@"\\wsl.localhost\", StringComparison.OrdinalIgnoreCase) ? PathKind.Wsl
                : PathKind.Network, text);
        var rooted = path.Length > 2 && char.IsAsciiLetter(path[0]) && path[1] == ':' && path[2] == '\\';
        if (!rooted && path.StartsWith('\\'))
        {
            // Git Bash's /c/folder; any other path from the root is a Linux one.
            if (!(path.Length > 3 && char.IsAsciiLetter(path[1]) && path[2] == '\\')) return new(PathKind.Wsl, text);
            path = char.ToUpperInvariant(path[1]) + ":" + path[2..];
            rooted = true;
        }
        if (!rooted)
        {
            if (Scheme().IsMatch(text) || path.StartsWith('~') || path.StartsWith('#')) return new(PathKind.None, target);
            if (string.IsNullOrEmpty(folder)) return new(PathKind.None, text);
            var from = Of(folder, null);
            // In a WSL thread a relative path is that system's.
            if (from.Kind != PathKind.Local) return new(from.Kind, text);
            path = from.Path.TrimEnd('\\') + "\\" + path;
        }
        // A device's name, or a stream of a file, hides in an ordinary path.
        if (path.IndexOf(':', 2) >= 0 || path.IndexOfAny(['<', '>', '"', '|', '?', '*']) >= 0
            || path.Split('\\').Any(part => DeviceName().IsMatch(part.Split('.')[0].TrimEnd(' ')))) return new(PathKind.Device, text);
        try
        {
            return new(PathKind.Local, System.IO.Path.GetFullPath(path), line);
        }
        catch (Exception e) when (e is ArgumentException or PathTooLongException or NotSupportedException)
        {
            return new(PathKind.None, text);
        }
    }

    /// <summary>The path from the thread's folder, or the whole one when it is elsewhere.</summary>
    public static string Relative(string path, string? folder)
    {
        if (string.IsNullOrEmpty(folder) || Of(folder, null) is not { Kind: PathKind.Local } from) return path;
        var relative = System.IO.Path.GetRelativePath(from.Path, path);
        return relative.StartsWith("..", StringComparison.Ordinal) ? path : relative;
    }
}
