using System.Globalization;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What the line that opens a code block names: a language, a file, or both.</summary>
public sealed partial record CodeFence(string Language, string? File)
{
    [GeneratedRegex(@"\b(?:title|file|filename|path)=(?:""([^""]+)""|'([^']+)'|(\S+))", RegexOptions.IgnoreCase)] private static partial Regex Named();
    [GeneratedRegex(@"^\d+:\d+:(.+)$")] private static partial Regex Lines();
    [GeneratedRegex(@"[/\\]|\.[A-Za-z][A-Za-z0-9]{0,9}$")] private static partial Regex Pathlike();

    static readonly HashSet<string> Shells = new(StringComparer.OrdinalIgnoreCase) { "sh", "bash", "zsh", "shell", "console", "shellscript", "shell-session" };
    // Those the client's "!" does not run: it is asked for them by name.
    static string? OtherShell(string language) => language.ToLowerInvariant() switch
    {
        "powershell" or "pwsh" or "ps1" or "ps" => "PowerShell", "cmd" or "bat" or "batch" => "cmd", "fish" => "fish", _ => null,
    };

    /// <summary>What the block's header says.</summary>
    public string Title => File ?? (Language.Length > 0 ? Language : "text");

    /// <summary>What tells its colours: the language, else the file's name.</summary>
    public string Colors => Language.Length > 0 ? Language : File ?? "";

    public static CodeFence Of(string info)
    {
        var text = info.Trim();
        string? file = null;
        if (Named().Match(text) is { Success: true } named) file = named.Groups.Values.Skip(1).First(g => g.Success).Value;
        var word = text.Split([' ', '\t', '{', ','], 2)[0];
        if (Named().IsMatch(word)) word = "";
        // "python src/tool.py": a file among the words after the language.
        else if (!Pathlike().IsMatch(word)) file ??= text.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries).Skip(1).Select(w => w.Trim('"', '\''))
            .FirstOrDefault(w => w.IndexOfAny(['=', '{', '}']) < 0 && !w.Contains("://") && Pathlike().IsMatch(w));
        if (Lines().Match(word) is { Success: true } lines) return new("", file ?? lines.Groups[1].Value);
        // "ts:src/app.ts", but not the drive of "C:\app.ts".
        if (word.IndexOf(':') is > 1 and var colon && Pathlike().IsMatch(word[(colon + 1)..])) return new(word[..colon], file ?? word[(colon + 1)..]);
        return file is null && Pathlike().IsMatch(word) ? new("", word) : new(word, file);
    }

    /// <summary>What to put in the message box so the session runs a shell block: null unless it is one closed line without a
    /// continuation and without control or invisible characters. A client that has no "!" is asked in words.</summary>
    public string? ToRun(string code, bool closed, bool bang)
    {
        var other = OtherShell(Language);
        if (!closed || other is null && !Shells.Contains(Language)) return null;
        // As it is written: a tab, or a second line even when it is empty, is no plain command.
        if (code.EnumerateRunes().Any(r => System.Text.Rune.GetUnicodeCategory(r) is UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.LineSeparator
                or UnicodeCategory.ParagraphSeparator or UnicodeCategory.PrivateUse or UnicodeCategory.OtherNotAssigned)) return null;
        var line = code.Trim();
        if (line.StartsWith("$ ", StringComparison.Ordinal)) line = line[2..].Trim();
        if (line.Length == 0 || line[^1] is '\\' or '`' or '^' or '|' || line.EndsWith("&&", StringComparison.Ordinal)) return null;
        return bang && other is null ? "! " + line : $"Run this command{(other is null ? "" : " in " + other)}: {line}";
    }
}
