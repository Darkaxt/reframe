using System.Text;
using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>What a watch keeps between its runs (<c>watch.json</c> beside the task's file): the command it last ran
/// (a changed command starts again from a baseline), the items it saw, key → line, and how many runs failed in a row.</summary>
public sealed record WatchState(string Command, Dictionary<string, string> Items, int Failures);

/// <summary>
/// Command watches: a scheduled task with <c>watch</c> (an argv) or <c>watch_source</c> (<see cref="WatchSources"/>)
/// runs its command at each run instead of typing its prompt; its stdout is one item per line keyed by the line's first
/// word, and only new or changed items wake its thread. These are the pure parts; the shell runs the command.
/// </summary>
public static class Watches
{
    public const string StateFile = "watch.json";
    /// <summary>The most item lines one wake shows.</summary>
    public const int MaxShown = 20;
    public static readonly TimeSpan MinInterval = TimeSpan.FromMinutes(1);
    public static readonly TimeSpan MaxBackoff = TimeSpan.FromHours(4);

    /// <summary>A line's key: its first whitespace-separated word.</summary>
    public static string KeyOf(string line)
    {
        var trimmed = line.TrimStart();
        var end = 0;
        while (end < trimmed.Length && !char.IsWhiteSpace(trimmed[end])) end++;
        return trimmed[..end];
    }

    /// <summary>The items of a run's output in order (blank lines left out; a key given twice: the later line, in the
    /// place of the first).</summary>
    public static List<KeyValuePair<string, string>> ParseItems(string output)
    {
        var items = new List<KeyValuePair<string, string>>();
        var at = new Dictionary<string, int>();
        foreach (var raw in output.Split('\n'))
        {
            var line = raw.TrimEnd('\r');
            if (line.Trim().Length == 0) continue;
            var key = KeyOf(line);
            if (at.TryGetValue(key, out var i)) items[i] = new(key, line);
            else
            {
                at[key] = items.Count;
                items.Add(new(key, line));
            }
        }
        return items;
    }

    /// <summary>The lines that wake: keys not seen before and, unless <paramref name="newOnly"/>, known keys whose line
    /// changed. Removed keys never wake; no <paramref name="previous"/> (a baseline) wakes nothing.</summary>
    public static List<string> NewItems(IReadOnlyDictionary<string, string>? previous, IEnumerable<KeyValuePair<string, string>> current, bool newOnly = false)
    {
        if (previous is null) return [];
        return current.Where(item => previous.TryGetValue(item.Key, out var old) ? !newOnly && old != item.Value : true).Select(item => item.Value).ToList();
    }

    /// <summary>New items added to those of a wake still waiting: one message, one line per key, the later line winning
    /// (in the place of the earlier).</summary>
    public static List<string> Merge(IReadOnlyList<string> pending, IReadOnlyList<string> added)
    {
        var merged = pending.ToList();
        foreach (var line in added)
        {
            var key = KeyOf(line);
            var i = merged.FindIndex(l => KeyOf(l) == key);
            if (i >= 0) merged[i] = line;
            else merged.Add(line);
        }
        return merged;
    }

    /// <summary>What the thread is told: the new lines (at most 20, then how many more), then the task's prompt if it has one.</summary>
    public static string WakeText(ScheduledTask task, IReadOnlyList<string> lines)
    {
        var sb = new StringBuilder($"[Reframe watch {task.Name} ({task.Id})] new items:");
        foreach (var line in lines.Take(MaxShown)) sb.Append('\n').Append(line);
        if (lines.Count > MaxShown) sb.Append($"\n… and {lines.Count - MaxShown} more");
        if (task.Prompt.Trim().Length > 0) sb.Append("\n\n").Append(task.Prompt.Trim());
        return sb.ToString();
    }

    /// <summary>The time between runs after <paramref name="failures"/> source errors in a row: the interval doubled per
    /// failure, at most 8 times it and at most 4 hours (never less than the interval itself), never under a minute.</summary>
    public static TimeSpan Backoff(TimeSpan interval, int failures)
    {
        if (interval < MinInterval) interval = MinInterval;
        if (failures <= 0) return interval;
        var factor = 1L << Math.Min(failures, 3);
        var longer = TimeSpan.FromTicks(interval.Ticks * factor);
        var cap = interval > MaxBackoff ? interval : MaxBackoff;
        return longer < cap ? longer : cap;
    }

    /// <summary>When a watch is due: as any task (<see cref="ScheduledTasks.NextDue"/>), but at least a minute after its
    /// last run and, after failures, the backed-off interval after it.</summary>
    public static DateTimeOffset? NextDue(ScheduledTask task, TaskRuns runs, int failures)
    {
        if (ScheduledTasks.NextDue(task, runs) is not { } due) return null;
        if (runs.LastRunAt is not { } lastMs) return due;
        var last = DateTimeOffset.FromUnixTimeMilliseconds(lastMs);
        var interval = due - last;
        var earliest = last + Backoff(interval, failures);
        return due > earliest ? due : earliest;
    }

    /// <summary>What identifies a watch's command: a changed one starts from a new baseline.</summary>
    public static string CommandKey(ScheduledTask task) =>
        task.WatchSource is { } source ? "source:" + source : JsonSerializer.Serialize(task.Watch ?? []);

    // ---------- the state file ----------

    public static WatchState? ReadState(string dir, string id)
    {
        try
        {
            var file = Path.Combine(dir, id, StateFile);
            if (!File.Exists(file)) return null;
            using var doc = JsonDocument.Parse(File.ReadAllText(file));
            var r = doc.RootElement;
            var items = new Dictionary<string, string>();
            if (r.TryGetProperty("items", out var i) && i.ValueKind == JsonValueKind.Object)
                foreach (var p in i.EnumerateObject())
                    if (p.Value.ValueKind == JsonValueKind.String) items[p.Name] = p.Value.GetString()!;
            return new WatchState(r.TryGetProperty("command", out var c) && c.ValueKind == JsonValueKind.String ? c.GetString()! : "", items,
                r.TryGetProperty("failures", out var f) && f.ValueKind == JsonValueKind.Number && f.TryGetInt32(out var n) ? n : 0);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
        {
            return null;
        }
    }

    /// <summary>Saves the state (written beside, then moved over the old file).</summary>
    public static void WriteState(string dir, string id, WatchState state)
    {
        var folder = Path.Combine(dir, id);
        if (!Directory.Exists(folder)) return;
        var temp = Path.Combine(folder, StateFile + ".tmp");
        File.WriteAllText(temp, JsonSerializer.Serialize(new { command = state.Command, items = state.Items, failures = state.Failures }), new UTF8Encoding(false));
        File.Move(temp, Path.Combine(folder, StateFile), true);
    }

    // ---------- the editor's command line ----------

    /// <summary>An argv as one line: words with spaces or quotes in double quotes (a quote in one doubled as \").</summary>
    public static string JoinCommand(IEnumerable<string> argv) =>
        string.Join(' ', argv.Select(a => a.Length > 0 && !a.Any(c => char.IsWhiteSpace(c) || c is '"' or '\'') ? a
            : "\"" + a.Replace("\\\"", "\\\\\"").Replace("\"", "\\\"") + "\""));

    /// <summary>A command line back into its argv: words split at spaces, "…" or '…' keep spaces, \" is a quote inside
    /// double quotes (other backslashes stay, as in Windows paths).</summary>
    public static List<string> SplitCommand(string line)
    {
        var argv = new List<string>();
        var word = new StringBuilder();
        var inWord = false;
        char quote = '\0';
        for (var i = 0; i < line.Length; i++)
        {
            var c = line[i];
            if (quote != '\0')
            {
                if (c == quote) quote = '\0';
                else if (quote == '"' && c == '\\' && i + 1 < line.Length && line[i + 1] == '"') word.Append(line[++i]);
                else word.Append(c);
            }
            else if (char.IsWhiteSpace(c))
            {
                if (inWord) argv.Add(word.ToString());
                word.Clear();
                inWord = false;
            }
            else
            {
                inWord = true;
                if (c is '"' or '\'') quote = c;
                else word.Append(c);
            }
        }
        if (inWord) argv.Add(word.ToString());
        return argv;
    }
}

/// <summary>A built-in watch source, <c>watch_source</c>: GitHub issues, pull requests or a file, read through the gh
/// CLI (run as an argv, never a shell) and turned into keyed lines.</summary>
public sealed record WatchSource(string Kind, string Owner, string Repo, string? Path, string? Ref, string State, string? Label, string? Author, bool NewOnly)
{
    public string RepoName => $"{Owner}/{Repo}";
}

public static class WatchSources
{
    public const int MaxLine = 300;
    public static readonly string[] Kinds = ["github-issues", "github-prs", "github-file"];

    static bool NameOk(string part) =>
        part.Length > 0 && part != "." && part != ".." && part.All(c => char.IsAsciiLetterOrDigit(c) || c is '-' or '_' or '.');

    /// <summary>The source, or why it is not one (as the host's tasks.rs source_problem).</summary>
    public static WatchSource? Parse(string text, out string? problem)
    {
        const string usage = "A source is github-issues:OWNER/REPO[?label=L&author=A&state=open|closed|all&new=only], github-prs:OWNER/REPO[?…] or github-file:OWNER/REPO/PATH[@REF].";
        problem = usage;
        var source = text.Trim();
        if (source.Any(c => char.IsWhiteSpace(c) || char.IsControl(c) || c is '"' or '\'' or '`'))
        {
            problem = "A source has no spaces or quotes.";
            return null;
        }
        var colon = source.IndexOf(':');
        if (colon < 0) return null;
        var (kind, rest) = (source[..colon], source[(colon + 1)..]);
        if (kind is "github-issues" or "github-prs")
        {
            var q = rest.IndexOf('?');
            var (repo, query) = q < 0 ? (rest, "") : (rest[..q], rest[(q + 1)..]);
            var parts = repo.Split('/');
            if (parts.Length != 2 || !NameOk(parts[0]) || !NameOk(parts[1])) return null;
            string state = "open";
            string? label = null, author = null;
            var newOnly = false;
            foreach (var pair in query.Split('&', StringSplitOptions.RemoveEmptyEntries))
            {
                var eq = pair.IndexOf('=');
                if (eq < 0)
                {
                    problem = $"{pair} is not key=value.";
                    return null;
                }
                var (key, value) = (pair[..eq], pair[(eq + 1)..]);
                var ok = key switch
                {
                    "label" => value.Length > 0 && !value.StartsWith('-'),
                    "author" => NameOk(value),
                    "state" => value is "open" or "closed" or "all",
                    "new" => value == "only",
                    _ => false,
                };
                if (!ok)
                {
                    problem = key is "label" or "author" or "state" or "new" ? $"{pair} has a value that is not allowed." : $"{key} is not label, author, state or new.";
                    return null;
                }
                switch (key)
                {
                    case "label": label = value; break;
                    case "author": author = value; break;
                    case "state": state = value; break;
                    default: newOnly = true; break;
                }
            }
            problem = null;
            return new WatchSource(kind, parts[0], parts[1], null, null, state, label, author, newOnly);
        }
        if (kind == "github-file")
        {
            var at = rest.LastIndexOf('@');
            var (path, reference) = at < 0 ? (rest, null) : (rest[..at], rest[(at + 1)..]);
            var parts = path.Split('/');
            if (parts.Length < 3 || !parts.All(NameOk)) return null;
            if (reference is not null && (reference.Length == 0 || reference.StartsWith('-') || !reference.All(c => char.IsAsciiLetterOrDigit(c) || c is '-' or '_' or '.' or '/'))) return null;
            problem = null;
            return new WatchSource(kind, parts[0], parts[1], string.Join('/', parts[2..]), reference, "open", null, null, false);
        }
        return null;
    }

    /// <summary>The gh command that reads the source.</summary>
    public static List<string> Argv(WatchSource source)
    {
        if (source.Kind == "github-file")
            return ["gh", "api", $"repos/{source.RepoName}/contents/{source.Path}{(source.Ref is { } r ? "?ref=" + r : "")}", "--jq", ".sha"];
        var argv = new List<string> { "gh", source.Kind == "github-prs" ? "pr" : "issue", "list", "-R", source.RepoName, "--state", source.State };
        if (source.Label is { } label) argv.AddRange(["--label", label]);
        if (source.Author is { } author) argv.AddRange(["--author", author]);
        argv.AddRange(["--limit", "100", "--json", "number,title,author,updatedAt,url"]);
        return argv;
    }

    /// <summary>gh's output as keyed lines: an issue or PR <c>#N updatedAt @author "title" url</c>, a file
    /// <c>path sha</c>. Throws JsonException on output that is not gh's.</summary>
    public static string Format(WatchSource source, string output)
    {
        if (source.Kind == "github-file")
        {
            var sha = output.Trim();
            if (sha.Length == 0 || !sha.All(char.IsAsciiHexDigit)) throw new JsonException("not a sha");
            return $"{source.Path} {sha}";
        }
        using var doc = JsonDocument.Parse(output);
        if (doc.RootElement.ValueKind != JsonValueKind.Array) throw new JsonException("not a list");
        var lines = new List<string>();
        foreach (var item in doc.RootElement.EnumerateArray())
        {
            if (item.ValueKind != JsonValueKind.Object || !item.TryGetProperty("number", out var number) || !number.TryGetInt64(out var n)) continue;
            string Str(JsonElement e, string key) => e.TryGetProperty(key, out var v) && v.ValueKind == JsonValueKind.String ? Clean(v.GetString()!) : "";
            var login = item.TryGetProperty("author", out var a) && a.ValueKind == JsonValueKind.Object ? Str(a, "login") : "";
            var line = $"#{n} {Str(item, "updatedAt")} @{(login.Length > 0 ? login : "ghost")} \"{Str(item, "title")}\" {Str(item, "url")}";
            lines.Add(line.Length > MaxLine ? line[..(MaxLine - 1)] + "…" : line);
        }
        return string.Join('\n', lines);
    }

    /// <summary>A title on one line: control characters (newlines among them) become spaces, runs of spaces one.</summary>
    static string Clean(string text)
    {
        var sb = new StringBuilder(text.Length);
        foreach (var c in text)
        {
            var ch = char.IsControl(c) ? ' ' : c;
            if (ch == ' ' && sb.Length > 0 && sb[^1] == ' ') continue;
            sb.Append(ch);
        }
        return sb.ToString().Trim();
    }

    /// <summary>A short reason for gh's failure: not installed, not logged in, else its first error line.</summary>
    public static string GhProblem(int? exit, string stderr)
    {
        if (exit is null) return "gh: not found on PATH";
        if (stderr.Contains("gh auth login", StringComparison.OrdinalIgnoreCase) || stderr.Contains("not logged", StringComparison.OrdinalIgnoreCase)) return "gh: not logged in";
        var first = stderr.Split('\n').Select(l => l.Trim()).FirstOrDefault(l => l.Length > 0) ?? "";
        if (first.Length > 120) first = first[..120] + "…";
        return first.Length > 0 ? $"gh: exit {exit}: {first}" : $"gh: exit {exit}";
    }
}
