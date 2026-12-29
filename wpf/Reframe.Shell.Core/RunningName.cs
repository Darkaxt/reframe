using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>One line that says what a command, monitor or agent does: the description the thread gave, else its command without
/// what only launches it: variables, <c>cd</c> and the like before it, a shell's <c>-c</c>, a gate that names its task.</summary>
public static class RunningName
{
    const int Longest = 200;
    const RegexOptions Options = RegexOptions.CultureInvariant;

    /// <summary>A statement that begins with one of these only prepares the next one.</summary>
    static readonly HashSet<string> Prepares = new(StringComparer.OrdinalIgnoreCase)
        { "cd", "pushd", "export", "set", "unset", "shopt", "source", ".", "true", ":", "mkdir", "umask", "Set-Location", "Push-Location" };

    static readonly HashSet<string> Shells = new(StringComparer.OrdinalIgnoreCase) { "sh", "bash", "zsh", "dash", "cmd", "pwsh", "powershell" };

    static readonly Regex Variable = new(@"\G(?:[A-Za-z_]\w*\+?=|\$(?:env:)?\w+\s*=\s*)", Options);
    static readonly Regex Runs = new(@"^(?:-\w*c|//?c|-Command)$", Options | RegexOptions.IgnoreCase);

    public static string Of(RunningKind kind, string? description, string? command)
    {
        // Without a description the client gives the command as one, shortened.
        if (Line(description) is { } said && !Repeats(description!, command)) return said;
        if (kind is RunningKind.Shell or RunningKind.Monitor && command is not null) return OfCommand(command);
        return Line(command) ?? kind switch { RunningKind.Agent => "an agent", RunningKind.Other => "background work", _ => "a shell command" };
    }

    static bool Repeats(string description, string? command)
    {
        if (command is null) return false;
        var said = description.Trim();
        var cut = said.LastIndexOf('…');
        if (cut > 40) said = said[..cut].TrimEnd();
        return command.Trim().StartsWith(said, StringComparison.Ordinal) && (cut > 40 || said.Length == command.Trim().Length);
    }

    public static string OfCommand(string command)
    {
        if (BackgroundWork.OwnerTaskIn(command) is { } task) return Line(task)!;
        var rest = command;
        for (var step = 0; step < 50; step++)
        {
            rest = SkipVariables(Begin(rest));
            var end = StatementEnd(rest);
            var statement = rest[..end].Trim();
            var after = Begin(rest[end..]);
            var first = Word(statement, 0);
            if (first.Text.Length == 0 || Prepares.Contains(first.Text))
            {
                if (after.Length == 0) break;
                rest = after;
            }
            else if (Inner(statement, first) is { } inner) rest = inner;
            else break;
        }
        return Line(rest) ?? Line(command) ?? "a shell command";
    }

    /// <summary>What a shell is given to run: <c>bash -lc '…'</c>, <c>cmd /c …</c>, <c>pwsh -Command …</c>.</summary>
    static string? Inner(string statement, (string Text, int End) first)
    {
        var name = first.Text[(first.Text.LastIndexOfAny(['/', '\\']) + 1)..];
        if (name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)) name = name[..^4];
        if (!Shells.Contains(name)) return null;
        for (var word = Word(statement, first.End); word.Text.Length > 0 && word.Text[0] is '-' or '/'; word = Word(statement, word.End))
        {
            if (!Runs.IsMatch(word.Text)) continue;
            var given = Word(statement, word.End);
            // cmd and PowerShell take the rest of the line, bash one argument.
            var all = statement[word.End..].Trim();
            var text = given.Text.Length > 0 && all.Length > 0 && all[0] is '"' or '\'' ? given.Text : all;
            return text.Trim().Length > 0 ? text : null;
        }
        return null;
    }

    /// <summary>Without the <c>NAME=value</c> in front, also PowerShell's <c>$env:NAME = value;</c>.</summary>
    static string SkipVariables(string text)
    {
        while (Variable.Match(text) is { Success: true } match)
        {
            var end = match.Length;
            // PowerShell's value is a whole statement; a shell's is a word, and may be empty: X= command.
            end = text[0] == '$' ? StatementEnd(text) : Scan(text, end, c => char.IsWhiteSpace(c) || c is ';' or '&');
            var rest = Begin(text[end..]);
            if (rest.Length == 0) break;
            text = rest;
        }
        return text;
    }

    /// <summary>From the next statement on, without the comments before it.</summary>
    static string Begin(string text)
    {
        for (text = text.TrimStart(' ', '\t', '\r', '\n', ';', '&'); text.StartsWith('#') && text.IndexOf('\n') is > 0 and var end;)
            text = text[end..].TrimStart(' ', '\t', '\r', '\n', ';', '&');
        return text;
    }

    /// <summary>Where the first statement ends: before a <c>;</c>, <c>&amp;&amp;</c> or line end outside quotes.</summary>
    static int StatementEnd(string text)
    {
        for (var at = 0; ; at++)
        {
            at = Scan(text, at, c => c is ';' or '&' or '\n');
            if (at >= text.Length) return text.Length;
            if (text[at] != '&' || at + 1 < text.Length && text[at + 1] == '&') return at;
        }
    }

    /// <summary>The next word from <paramref name="from"/>, without its quotes, and where it ends.</summary>
    static (string Text, int End) Word(string text, int from)
    {
        while (from < text.Length && char.IsWhiteSpace(text[from])) from++;
        var end = Scan(text, from, char.IsWhiteSpace);
        var word = text[from..end];
        if (word.Length >= 2 && word[0] is '"' or '\'' && word[^1] == word[0])
            word = word[0] == '"' ? word[1..^1].Replace("\\\"", "\"") : word[1..^1].Replace("'\\''", "'");
        return (word, end);
    }

    /// <summary>The first character that <paramref name="stops"/> outside quotes and <c>$(…)</c>, or the text's end.</summary>
    static int Scan(string text, int from, Func<char, bool> stops)
    {
        var (quote, depth) = ('\0', 0);
        for (var i = from; i < text.Length; i++)
        {
            var c = text[i];
            if (quote == '\'') { if (c == '\'') quote = '\0'; }
            else if (c == '\\' && i + 1 < text.Length && text[i + 1] is '"' or '\'' or '\\' or ' ') i++;
            else if (quote == '"') { if (c == '"') quote = '\0'; }
            else if (c is '"' or '\'') quote = c;
            else if (c == '(') depth++;
            else if (c == ')' && depth > 0) depth--;
            else if (depth == 0 && stops(c)) return i;
        }
        return text.Length;
    }

    /// <summary>The text's first line with something in it, not longer than <see cref="Longest"/>.</summary>
    static string? Line(string? text)
    {
        var line = text?.Split('\n').Select(l => Regex.Replace(l, @"\s+", " ").Trim()).FirstOrDefault(l => l.Length > 0);
        return line is { Length: > Longest } ? line[..(Longest - 1)].TrimEnd() + "…" : line;
    }
}
