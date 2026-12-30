using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What a watch keeps between its runs (<c>watch.json</c> beside the task's file): the command it last ran
/// (a changed command starts again from a baseline), the items it saw, key → line, and how many runs failed in a row,
/// with the command that failed (<see cref="Failing"/>): a changed command does not inherit its back-off.</summary>
/// <param name="Pending">The new items of a wake that had not reached its thread when the shell stopped: it is given again
/// at the next start.</param>
public sealed record WatchState(string Command, Dictionary<string, string> Items, int Failures, string? Failing = null, List<string>? Pending = null, long? PendingFor = null);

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
    /// changed. Removed keys never wake; no <paramref name="previous"/> (a baseline) wakes nothing, unless
    /// <paramref name="baselineNone"/>: then every item is new.</summary>
    public static List<string> NewItems(IReadOnlyDictionary<string, string>? previous, IEnumerable<KeyValuePair<string, string>> current, bool newOnly = false, bool baselineNone = false)
    {
        if (previous is null) return baselineNone ? current.Select(item => item.Value).ToList() : [];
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

    /// <summary>The source errors in a row that back the watch off: those of its current command only (a watch changed
    /// after failing, or a state from before failures were tied to their command, runs on schedule again).</summary>
    public static int FailuresOf(WatchState? state, ScheduledTask task) =>
        state is { Failing: { } failing } && failing == CommandKey(task) ? state.Failures : 0;

    /// <summary>A watch argv's program: a bare bash or sh is Git's bash (the shell the threads' commands use), not
    /// Windows' own bash.exe, which is WSL's and cannot open Windows paths. <paramref name="gitBash"/>: the configured
    /// Git bash (CLAUDE_CODE_GIT_BASH_PATH), else the usual install places are tried.</summary>
    public static string ProgramOf(string program, string? gitBash, string? programFiles, Func<string, bool> exists)
    {
        if (program is not ("bash" or "bash.exe" or "sh" or "sh.exe")) return program;
        IEnumerable<string?> candidates = [gitBash, programFiles is null ? null : Path.Combine(programFiles, "Git", "bin", "bash.exe")];
        return candidates.FirstOrDefault(c => !string.IsNullOrWhiteSpace(c) && exists(c)) ?? program;
    }

    /// <summary>What identifies a watch's command: a changed one starts from a new baseline.</summary>
    public static string CommandKey(ScheduledTask task) =>
        task.WatchSource is { } source ? "source:" + source : JsonSerializer.Serialize(task.Watch ?? []);

    // ---------- the state file ----------

    /// <summary>The state; null when there is none, or its file holds none. One that cannot be read just now is an <see cref="IOException"/> or an
    /// <see cref="UnauthorizedAccessException"/>: whoever would write or drop something for want of a state leaves it as it is and tries again (#1108).</summary>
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
                r.TryGetProperty("failures", out var f) && f.ValueKind == JsonValueKind.Number && f.TryGetInt32(out var n) ? n : 0,
                r.TryGetProperty("failing", out var g) && g.ValueKind == JsonValueKind.String ? g.GetString() : null,
                r.TryGetProperty("pending", out var w) && w.ValueKind == JsonValueKind.Array
                    ? w.EnumerateArray().Where(l => l.ValueKind == JsonValueKind.String).Select(l => l.GetString()!).ToList() : null,
                r.TryGetProperty("pending_for", out var u) && u.ValueKind == JsonValueKind.Number && u.TryGetInt64(out var at) ? at : null);
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException or JsonException or InvalidOperationException)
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
        File.WriteAllText(temp, JsonSerializer.Serialize(new { command = state.Command, items = state.Items, failures = state.Failures, failing = state.Failing, pending = state.Pending, pending_for = state.PendingFor }), new UTF8Encoding(false));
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

/// <summary>A built-in watch source, <c>watch_source</c>: GitHub issues, pull requests, a file, releases, a branch's
/// head commit or tags, read through the gh CLI (run as an argv, never a shell) and turned into keyed lines.
/// <see cref="Ref"/> is a file's ref or a commits source's branch; <see cref="BaselineNone"/> (<c>baseline=none</c>, implied
/// by <c>after=TAG</c>): the first run reports every item as new.</summary>
public sealed record WatchSource(string Kind, string Owner, string Repo, string? Path, string? Ref, string State, string? Label, string? Author, bool NewOnly,
    bool StableOnly = false, string? Match = null, string? After = null, bool BaselineNone = false)
{
    public string RepoName => $"{Owner}/{Repo}";
}

public static class WatchSources
{
    public const int MaxLine = 300;
    public const int MaxMatch = 200;
    public const int MaxSubject = 120;
    public static readonly string[] Kinds = ["github-issues", "github-prs", "github-file", "github-releases", "github-commits", "github-tags"];
    static readonly TimeSpan RegexTimeout = TimeSpan.FromMilliseconds(200);
    /// <summary>A tag that looks like a prerelease: -dev, -alpha, -beta, -rc, -pre, -nightly or -snapshot after a - or a dot.</summary>
    static readonly Regex PrereleaseTag = new(@"[-.](dev|alpha|beta|rc|pre|nightly|snapshot)", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant, RegexTimeout);

    const string Usage = "A source is github-issues:OWNER/REPO[?label=L&author=A&state=open|closed|all&new=only], github-prs:OWNER/REPO[?…], "
        + "github-file:OWNER/REPO/PATH[@REF], github-releases:OWNER/REPO[?stable=only&match=REGEX&after=TAG], github-commits:OWNER/REPO[@BRANCH] "
        + "or github-tags:OWNER/REPO[?stable=only&match=REGEX]; any of them also takes baseline=none.";

    static string[] ParamsOf(string kind) => kind switch
    {
        "github-issues" or "github-prs" => ["label", "author", "state", "new", "baseline"],
        "github-releases" => ["stable", "match", "after", "baseline"],
        "github-tags" => ["stable", "match", "baseline"],
        _ => ["baseline"],
    };

    static bool NameOk(string part) =>
        part.Length > 0 && part != "." && part != ".." && part.All(c => char.IsAsciiLetterOrDigit(c) || c is '-' or '_' or '.');

    static bool RefOk(string reference) =>
        reference.Length > 0 && !reference.StartsWith('-') && !reference.Contains("..") && reference.All(c => char.IsAsciiLetterOrDigit(c) || c is '-' or '_' or '.' or '/');

    static bool MatchOk(string pattern)
    {
        if (pattern.Length == 0 || pattern.Length > MaxMatch || pattern.Any(char.IsControl)) return false;
        try
        {
            _ = new Regex(pattern, RegexOptions.CultureInvariant, RegexTimeout);
            return true;
        }
        catch (ArgumentException)
        {
            return false;
        }
    }

    /// <summary>The source, or why it is not one (as the host's tasks.rs source_problem).</summary>
    public static WatchSource? Parse(string text, out string? problem)
    {
        problem = Usage;
        var source = text.Trim();
        if (source.Any(c => char.IsWhiteSpace(c) || char.IsControl(c) || c is '"' or '\'' or '`'))
        {
            problem = "A source has no spaces or quotes.";
            return null;
        }
        var colon = source.IndexOf(':');
        if (colon < 0) return null;
        var (kind, rest) = (source[..colon], source[(colon + 1)..]);
        if (!Kinds.Contains(kind)) return null;
        var q = rest.IndexOf('?');
        var (where, query) = q < 0 ? (rest, "") : (rest[..q], rest[(q + 1)..]);
        var allowed = ParamsOf(kind);
        string state = "open";
        string? label = null, author = null, match = null, after = null;
        bool newOnly = false, stableOnly = false, baselineNone = false;
        foreach (var pair in query.Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            var eq = pair.IndexOf('=');
            if (eq < 0)
            {
                problem = $"{pair} is not key=value. {Usage}";
                return null;
            }
            var (key, value) = (pair[..eq], pair[(eq + 1)..]);
            if (!allowed.Contains(key))
            {
                problem = $"{key} is not a parameter of {kind} ({string.Join(", ", allowed)}). {Usage}";
                return null;
            }
            var ok = key switch
            {
                "label" => value.Length > 0 && !value.StartsWith('-'),
                "author" or "after" => NameOk(value),
                "state" => value is "open" or "closed" or "all",
                "new" or "stable" => value == "only",
                "baseline" => value == "none",
                "match" => MatchOk(value),
                _ => false,
            };
            if (!ok)
            {
                problem = $"{pair} has a value that is not allowed.";
                return null;
            }
            switch (key)
            {
                case "label": label = value; break;
                case "author": author = value; break;
                case "state": state = value; break;
                case "new": newOnly = true; break;
                case "stable": stableOnly = true; break;
                case "match": match = value; break;
                case "after": after = value; baselineNone = true; break;
                default: baselineNone = true; break;
            }
        }
        string? path = null, reference = null;
        if (kind == "github-file")
        {
            var at = where.LastIndexOf('@');
            (where, reference) = at < 0 ? (where, null) : (where[..at], where[(at + 1)..]);
            var all = where.Split('/');
            if (all.Length < 3 || !all.All(NameOk)) return null;
            path = string.Join('/', all[2..]);
            where = $"{all[0]}/{all[1]}";
        }
        else if (kind == "github-commits")
        {
            var at = where.IndexOf('@');
            (where, reference) = at < 0 ? (where, null) : (where[..at], where[(at + 1)..]);
        }
        if (reference is not null && !RefOk(reference)) return null;
        var parts = where.Split('/');
        if (parts.Length != 2 || !NameOk(parts[0]) || !NameOk(parts[1])) return null;
        problem = null;
        return new WatchSource(kind, parts[0], parts[1], path, reference, state, label, author, newOnly, stableOnly, match, after, baselineNone);
    }

    /// <summary>The gh command that reads the source.</summary>
    public static List<string> Argv(WatchSource source)
    {
        switch (source.Kind)
        {
            case "github-file":
                return ["gh", "api", $"repos/{source.RepoName}/contents/{source.Path}{(source.Ref is { } r ? "?ref=" + r : "")}", "--jq", ".sha"];
            case "github-releases":
                return ["gh", "release", "list", "-R", source.RepoName, "-L", "30", "--json", "tagName,name,publishedAt,isPrerelease,isDraft,isLatest"];
            case "github-commits":
                // Only the sha and the message: the full commit (its files and patches) could pass the output cap.
                return ["gh", "api", $"repos/{source.RepoName}/commits/{source.Ref ?? "HEAD"}", "--jq", "{sha: .sha, message: .commit.message}"];
            case "github-tags":
                return ["gh", "api", $"repos/{source.RepoName}/tags?per_page=30"];
        }
        var argv = new List<string> { "gh", source.Kind == "github-prs" ? "pr" : "issue", "list", "-R", source.RepoName, "--state", source.State };
        if (source.Label is { } label) argv.AddRange(["--label", label]);
        if (source.Author is { } author) argv.AddRange(["--author", author]);
        argv.AddRange(["--limit", "100", "--json", "number,title,author,updatedAt,url"]);
        return argv;
    }

    /// <summary>Whether a release or tag passes the source's stable=only and match=REGEX.</summary>
    static bool Keeps(WatchSource source, string tag, bool prerelease) =>
        !(source.StableOnly && (prerelease || PrereleaseTag.IsMatch(tag)))
        && (source.Match is not { } m || Regex.IsMatch(tag, m, RegexOptions.CultureInvariant, RegexTimeout));

    static string Str(JsonElement e, string key) => e.TryGetProperty(key, out var v) && v.ValueKind == JsonValueKind.String ? Clean(v.GetString()!) : "";

    static string Cap(string line) => line.Length > MaxLine ? line[..(MaxLine - 1)] + "…" : line;

    static JsonElement.ArrayEnumerator ArrayOf(JsonDocument doc) =>
        doc.RootElement.ValueKind == JsonValueKind.Array ? doc.RootElement.EnumerateArray() : throw new JsonException("not a list");

    /// <summary>gh's output as keyed lines: an issue or PR <c>#N updatedAt @author "title" url</c>, a file
    /// <c>path sha</c>, a release <c>tag publishedAt "name" [prerelease]</c>, a branch head <c>branch sha subject</c>, a tag
    /// <c>name sha</c>. Throws JsonException on output that is not gh's.</summary>
    public static string Format(WatchSource source, string output)
    {
        if (source.Kind == "github-file")
        {
            var sha = output.Trim();
            if (sha.Length == 0 || !sha.All(char.IsAsciiHexDigit)) throw new JsonException("not a sha");
            return $"{source.Path} {sha}";
        }
        using var doc = JsonDocument.Parse(output);
        var lines = new List<string>();
        switch (source.Kind)
        {
            case "github-releases":
                FormatReleases(source, doc, lines);
                break;
            case "github-commits":
            {
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) throw new JsonException("not a commit");
                var sha = Str(root, "sha");
                if (sha.Length == 0 || !sha.All(char.IsAsciiHexDigit)) throw new JsonException("not a sha");
                var message = root.TryGetProperty("message", out var m) && m.ValueKind == JsonValueKind.String ? m.GetString()! : "";
                var subject = Clean(message.Split('\n')[0]);
                if (subject.Length > MaxSubject) subject = subject[..(MaxSubject - 1)] + "…";
                lines.Add(Cap($"{source.Ref ?? "HEAD"} {sha} {subject}".TrimEnd()));
                break;
            }
            case "github-tags":
                foreach (var tag in ArrayOf(doc))
                {
                    if (tag.ValueKind != JsonValueKind.Object) continue;
                    var name = Str(tag, "name");
                    if (name.Length == 0 || name.Contains(' ') || !Keeps(source, name, false)) continue;
                    var sha = tag.TryGetProperty("commit", out var c) && c.ValueKind == JsonValueKind.Object ? Str(c, "sha") : "";
                    lines.Add(Cap($"{name} {sha}".TrimEnd()));
                }
                break;
            default:
                foreach (var item in ArrayOf(doc))
                {
                    if (item.ValueKind != JsonValueKind.Object || !item.TryGetProperty("number", out var number) || !number.TryGetInt64(out var n)) continue;
                    var login = item.TryGetProperty("author", out var a) && a.ValueKind == JsonValueKind.Object ? Str(a, "login") : "";
                    lines.Add(Cap($"#{n} {Str(item, "updatedAt")} @{(login.Length > 0 ? login : "ghost")} \"{Str(item, "title")}\" {Str(item, "url")}"));
                }
                break;
        }
        return string.Join('\n', lines);
    }

    /// <summary>Releases (drafts never), those after <c>after=TAG</c>'s publication if the tag is listed, then
    /// stable=only and match=REGEX; in gh's order (newest first).</summary>
    static void FormatReleases(WatchSource source, JsonDocument doc, List<string> lines)
    {
        static DateTimeOffset? When(string text) =>
            DateTimeOffset.TryParse(text, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var d) ? d : null;
        var releases = new List<(string Tag, string Published, string Name, bool Prerelease)>();
        foreach (var item in ArrayOf(doc))
        {
            if (item.ValueKind != JsonValueKind.Object) continue;
            if (item.TryGetProperty("isDraft", out var draft) && draft.ValueKind == JsonValueKind.True) continue;
            var tag = Str(item, "tagName");
            if (tag.Length == 0 || tag.Contains(' ')) continue;
            releases.Add((tag, Str(item, "publishedAt"), Str(item, "name"), item.TryGetProperty("isPrerelease", out var pre) && pre.ValueKind == JsonValueKind.True));
        }
        var marked = source.After is { } after ? releases.FindIndex(r => r.Tag == after) : -1;
        var since = marked >= 0 ? When(releases[marked].Published) : null;
        foreach (var r in releases)
        {
            if (since is { } s && !(When(r.Published) is { } p && p > s)) continue;
            if (!Keeps(source, r.Tag, r.Prerelease)) continue;
            lines.Add(Cap($"{r.Tag} {r.Published} \"{r.Name}\"{(r.Prerelease ? " prerelease" : "")}"));
        }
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
