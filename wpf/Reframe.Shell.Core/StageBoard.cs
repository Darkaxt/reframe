using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>The tracked repositories and stage owners found in <c>&lt;profile&gt;/stages/*.json</c>.</summary>
public sealed record StageRecords(IReadOnlyList<string> Repositories, IReadOnlyDictionary<string, string> Owners);

/// <summary>Fields parsed from an issue body's <c>## Current state</c> section.</summary>
public sealed record StageState(string? Next, string? WaitingFor, DateTimeOffset? Updated);

/// <summary>An active or blocked stage issue shown in the Stages pane.</summary>
public sealed record StageItem(
    int Number,
    string Title,
    string Url,
    string? Milestone,
    string? Next,
    string? WaitingFor,
    DateTimeOffset LastUpdated,
    string? OwnerThreadId);

/// <summary>An open bug issue listed under a repository.</summary>
public sealed record StageBug(int Number, string Title, string Url);

/// <summary>One repository's stage and bug summary read from GitHub.</summary>
public sealed record StageRepoData(
    string NameWithOwner,
    IReadOnlyList<StageItem> Active,
    IReadOnlyList<StageItem> Blocked,
    int NotStartedCount,
    int OpenBugCount,
    IReadOnlyList<StageBug> Bugs,
    int NotShownCount = 0);

/// <summary>The outcome of reading one repository from GitHub.</summary>
public sealed record StageRepoResult(StageRepoData? Data, string? Error);

/// <summary>A repository's displayed state: its last good data and read time (if any), and the latest error (if any).</summary>
public sealed record StageRepoSnapshot(string Repo, StageRepoData? Data, DateTimeOffset? ReadAt, string? Error)
{
    public string DisplayName => Data?.NameWithOwner ?? Repo;
}

/// <summary>
/// Pure data and GitHub reader for the Stages pane (R9): scans <c>&lt;profile&gt;/stages/*.json</c> read-only for
/// tracked repositories and owner threads, reads a repository's open stage and bug issues through <c>gh api graphql</c>
/// (20 s limit), parses <c>## Current state</c>, and evaluates staleness and the 5-minute refresh window.
/// <see cref="StageReads"/> decides when a repository is read.
/// </summary>
public static partial class StageBoard
{
    public static readonly TimeSpan RefreshInterval = TimeSpan.FromMinutes(5);
    public static readonly TimeSpan StaleAfter = TimeSpan.FromDays(3);
    public static readonly TimeSpan GhTimeout = TimeSpan.FromSeconds(20);
    public const int MaxConcurrency = 3;
    const int StdoutCap = 4 * 1024 * 1024;
    const int StderrCap = 4 * 1024;

    public const string GraphQlQuery = """
        query($owner: String!, $name: String!) {
          repository(owner: $owner, name: $name) {
            nameWithOwner
            stages: issues(states: OPEN, labels: ["stage"]) { totalCount }
            active: issues(states: OPEN, labels: ["stage:active"], first: 50, orderBy: {field: UPDATED_AT, direction: ASC}) {
              totalCount
              nodes { ...stage labels(first: 100) { nodes { name } } }
            }
            blocked: issues(states: OPEN, labels: ["stage:blocked"], first: 50, orderBy: {field: UPDATED_AT, direction: ASC}) {
              totalCount
              nodes { ...stage }
            }
            bugs: issues(states: OPEN, labels: ["bug"], first: 5, orderBy: {field: UPDATED_AT, direction: DESC}) {
              totalCount
              nodes {
                number
                title
                url
              }
            }
          }
        }
        fragment stage on Issue {
          number
          title
          url
          body
          updatedAt
          milestone { title }
        }
        """;

    [GeneratedRegex(@"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", RegexOptions.CultureInvariant)]
    private static partial Regex RepoPattern();

    public static bool IsValidRepo(string? repo) => !string.IsNullOrEmpty(repo) && RepoPattern().IsMatch(repo);

    /// <summary>Parses a stage issue reference (<c>owner/repo#12</c>).</summary>
    public static bool TryParseIssue(string? issue, out string repo, out int number)
    {
        repo = "";
        number = 0;
        if (string.IsNullOrWhiteSpace(issue)) return false;
        var hash = issue.IndexOf('#');
        if (hash <= 0 || hash != issue.LastIndexOf('#') || hash == issue.Length - 1) return false;
        var candidate = issue[..hash];
        if (!IsValidRepo(candidate)) return false;
        if (!int.TryParse(issue[(hash + 1)..], NumberStyles.None, CultureInfo.InvariantCulture, out var n) || n <= 0)
            return false;
        repo = candidate.ToLowerInvariant();
        number = n;
        return true;
    }

    /// <summary>Scans <paramref name="stagesDir"/> read-only for distinct repositories and owning threads.
    /// Broken, unreadable or half-written files are skipped.</summary>
    public static StageRecords ScanRecords(string stagesDir)
    {
        var repos = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var bestOwner = new Dictionary<string, (string ThreadId, ulong Epoch)>(StringComparer.OrdinalIgnoreCase);
        IEnumerable<string> files;
        try
        {
            if (!Directory.Exists(stagesDir)) return new StageRecords([], new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase));
            // Top directory only: subfolders like stages/reminded/ hold non-stage files.
            files = Directory.EnumerateFiles(stagesDir, "*.json", SearchOption.TopDirectoryOnly);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return new StageRecords([], new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase));
        }

        foreach (var file in files)
        {
            var threadId = Path.GetFileNameWithoutExtension(file);
            if (string.IsNullOrWhiteSpace(threadId)) continue;
            try
            {
                using var doc = JsonDocument.Parse(ReadShared(file));
                var root = doc.RootElement;
                if (root.ValueKind != JsonValueKind.Object) continue;
                if (!root.TryGetProperty("issue", out var issueEl) || issueEl.ValueKind != JsonValueKind.String) continue;
                if (!TryParseIssue(issueEl.GetString(), out var repo, out var number)) continue;
                repos.Add(repo);
                ulong epoch = 0;
                if (root.TryGetProperty("owner_epoch", out var epochEl) && epochEl.ValueKind == JsonValueKind.Number)
                    epochEl.TryGetUInt64(out epoch);
                if (epoch == 0) continue;
                var key = $"{repo}#{number}";
                if (!bestOwner.TryGetValue(key, out var existing)
                    || epoch > existing.Epoch
                    || (epoch == existing.Epoch && string.CompareOrdinal(threadId, existing.ThreadId) < 0))
                    bestOwner[key] = (threadId, epoch);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
            {
                // Half-written or broken record: skip without failing the scan.
            }
        }

        var owners = bestOwner.ToDictionary(kv => kv.Key, kv => kv.Value.ThreadId, StringComparer.OrdinalIgnoreCase);
        var sorted = repos.OrderBy(r => r, StringComparer.OrdinalIgnoreCase).ToList();
        return new StageRecords(sorted, owners);
    }

    /// <summary>Extracts <c>**Next:**</c>, <c>**Waiting for:**</c> and <c>**Updated:**</c> from the
    /// <c>## Current state</c> section outside code fences (CRLF or LF).</summary>
    public static StageState ParseState(string? body)
    {
        if (string.IsNullOrEmpty(body)) return new StageState(null, null, null);
        char fenceChar = '\0';
        var fenceLen = 0;
        var inSection = false;
        string? next = null;
        string? waitingFor = null;
        DateTimeOffset? updated = null;

        foreach (var raw in body.Split('\n'))
        {
            var line = raw.TrimEnd('\r');
            var trimmed = line.Trim();
            if (trimmed.Length > 0 && (trimmed[0] == '`' || trimmed[0] == '~'))
            {
                var ch = trimmed[0];
                var run = 0;
                while (run < trimmed.Length && trimmed[run] == ch) run++;
                if (fenceChar != '\0')
                {
                    if (fenceChar == ch && run >= fenceLen && trimmed[run..].Trim().Length == 0)
                    {
                        fenceChar = '\0';
                        fenceLen = 0;
                    }
                    continue;
                }
                if (run >= 3 && (ch == '~' || !trimmed[run..].Contains('`')))
                {
                    fenceChar = ch;
                    fenceLen = run;
                    continue;
                }
            }
            if (fenceChar != '\0') continue;

            var leadingSpaces = 0;
            while (leadingSpaces < line.Length && line[leadingSpaces] == ' ') leadingSpaces++;
            var afterSpaces = line[leadingSpaces..];
            if (leadingSpaces <= 3 && (afterSpaces.StartsWith("## ", StringComparison.Ordinal) || afterSpaces.StartsWith("# ", StringComparison.Ordinal)))
            {
                if (inSection) break;
                if (trimmed == "## Current state") inSection = true;
                continue;
            }
            if (!inSection) continue;

            if (TryParseField(trimmed, out var key, out var value) && value.Length > 0)
            {
                switch (key)
                {
                    case "Next": next = value; break;
                    case "Waiting for": waitingFor = value; break;
                    case "Updated":
                        if (DateTimeOffset.TryParseExact(value, "yyyy-MM-dd HH:mm 'UTC'", CultureInfo.InvariantCulture,
                            DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal, out var parsed))
                            updated = parsed;
                        break;
                }
            }
        }

        return new StageState(next, waitingFor, updated);
    }

    static bool TryParseField(string line, out string key, out string value)
    {
        key = "";
        value = "";
        if (!line.StartsWith("**", StringComparison.Ordinal)) return false;
        var sep = line.IndexOf(":**", 2, StringComparison.Ordinal);
        if (sep <= 2) return false;
        key = line[2..sep];
        value = line[(sep + 3)..].Trim();
        return true;
    }

    /// <summary>Parses a <c>gh api graphql</c> response for <paramref name="repo"/>.</summary>
    public static StageRepoResult ParseGraphQl(string repo, string json, IReadOnlyDictionary<string, string> owners)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object) return new StageRepoResult(null, "Unreadable answer from GitHub");

            if (!root.TryGetProperty("data", out var data)
                || data.ValueKind != JsonValueKind.Object
                || !data.TryGetProperty("repository", out var repoEl)
                || repoEl.ValueKind != JsonValueKind.Object)
            {
                return new StageRepoResult(null, GraphQlError(root) ?? "Repository not found or access refused");
            }

            // An answer with an error in it may lack issues: what was read before is better.
            if (GraphQlError(root) is { } partial) return new StageRepoResult(null, partial);

            var nameWithOwner = Str(repoEl, "nameWithOwner");
            if (string.IsNullOrEmpty(nameWithOwner)) nameWithOwner = repo;

            // Those with the blocked label too, by number.
            var alsoBlocked = new HashSet<int>();
            List<StageItem> Stages(string set, out int total)
            {
                total = 0;
                var items = new List<StageItem>();
                if (!repoEl.TryGetProperty(set, out var issues) || issues.ValueKind != JsonValueKind.Object) return items;
                total = Total(issues);
                if (!issues.TryGetProperty("nodes", out var nodes) || nodes.ValueKind != JsonValueKind.Array) return items;
                foreach (var node in nodes.EnumerateArray())
                {
                    if (node.ValueKind != JsonValueKind.Object) continue;
                    if (!node.TryGetProperty("number", out var numEl) || !numEl.TryGetInt32(out var number)) continue;
                    var milestone = node.TryGetProperty("milestone", out var msEl) && msEl.ValueKind == JsonValueKind.Object
                        ? NullIfEmpty(Str(msEl, "title")) : null;
                    if (HasLabel(node, "stage:blocked")) alsoBlocked.Add(number);
                    var state = ParseState(Str(node, "body"));
                    items.Add(new StageItem(number, Str(node, "title"), Str(node, "url"), milestone, state.Next, state.WaitingFor,
                        state.Updated ?? ParseIso(Str(node, "updatedAt")), FindOwner(owners, nameWithOwner, repo, number)));
                }
                return items;
            }

            var blocked = Stages("blocked", out var blockedTotal);
            var active = Stages("active", out var activeTotal);
            var complete = active.Count >= activeTotal;
            // One with both labels is blocked, also when the blocked ones that were fetched end before it.
            blocked.AddRange(active.Where(a => alsoBlocked.Contains(a.Number) && blocked.All(b => b.Number != a.Number)));
            active.RemoveAll(a => blocked.Any(b => b.Number == a.Number));
            complete &= blocked.Count >= blockedTotal;
            active = [.. active.OrderByDescending(i => i.LastUpdated)];
            blocked = [.. blocked.OrderByDescending(i => i.LastUpdated)];
            var stagesTotal = repoEl.TryGetProperty("stages", out var stagesEl) && stagesEl.ValueKind == JsonValueKind.Object ? Total(stagesEl) : 0;
            var rest = Math.Max(0, stagesTotal - active.Count - blocked.Count);
            // Beyond what was fetched it is not known how many are active: they are only counted.
            var (notStarted, notShown) = complete ? (rest, 0) : (0, Math.Max(1, rest));

            var bugCount = 0;
            var bugs = new List<StageBug>();
            if (repoEl.TryGetProperty("bugs", out var bugsEl) && bugsEl.ValueKind == JsonValueKind.Object)
            {
                if (bugsEl.TryGetProperty("totalCount", out var tc) && tc.TryGetInt32(out var count)) bugCount = count;
                if (bugsEl.TryGetProperty("nodes", out var bugNodes) && bugNodes.ValueKind == JsonValueKind.Array)
                {
                    foreach (var node in bugNodes.EnumerateArray())
                    {
                        if (bugs.Count >= 5) break;
                        if (node.ValueKind != JsonValueKind.Object) continue;
                        if (!node.TryGetProperty("number", out var numEl) || !numEl.TryGetInt32(out var number)) continue;
                        bugs.Add(new StageBug(number, Str(node, "title"), Str(node, "url")));
                    }
                }
            }

            return new StageRepoResult(new StageRepoData(nameWithOwner, active, blocked, notStarted, bugCount, bugs, notShown), null);
        }
        catch (JsonException)
        {
            return new StageRepoResult(null, "Unreadable answer from GitHub");
        }
    }

    static string? FindOwner(IReadOnlyDictionary<string, string> owners, string nameWithOwner, string repo, int number)
    {
        if (owners.TryGetValue($"{nameWithOwner}#{number}", out var tid)) return tid;
        if (owners.TryGetValue($"{repo}#{number}", out tid)) return tid;
        return null;
    }

    static bool HasLabel(JsonElement node, string label) =>
        node.TryGetProperty("labels", out var labels) && labels.ValueKind == JsonValueKind.Object
        && labels.TryGetProperty("nodes", out var names) && names.ValueKind == JsonValueKind.Array
        && names.EnumerateArray().Any(l => l.ValueKind == JsonValueKind.Object && Str(l, "name").Equals(label, StringComparison.OrdinalIgnoreCase));

    static int Total(JsonElement issues) => issues.TryGetProperty("totalCount", out var total) && total.TryGetInt32(out var count) ? count : 0;

    static string? GraphQlError(JsonElement root)
    {
        if (!root.TryGetProperty("errors", out var errors) || errors.ValueKind != JsonValueKind.Array) return null;
        foreach (var err in errors.EnumerateArray())
            if (err.ValueKind == JsonValueKind.Object && err.TryGetProperty("message", out var msg) && msg.ValueKind == JsonValueKind.String)
                return FirstLine(msg.GetString()!);
        return null;
    }

    static string Str(JsonElement e, string key) =>
        e.TryGetProperty(key, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString()! : "";

    static string? NullIfEmpty(string s) => string.IsNullOrWhiteSpace(s) ? null : s.Trim();

    static DateTimeOffset ParseIso(string text) =>
        DateTimeOffset.TryParse(text, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal | DateTimeStyles.AdjustToUniversal, out var dt)
            ? dt : DateTimeOffset.MinValue;

    public static bool IsStale(DateTimeOffset lastUpdated, DateTimeOffset now) => now - lastUpdated >= StaleAfter;

    public static bool CanRefresh(DateTimeOffset? lastReadAt, DateTimeOffset now) =>
        lastReadAt is null || now - lastReadAt.Value >= RefreshInterval;

    public static DateTimeOffset? NextRefreshAt(DateTimeOffset? lastReadAt) =>
        lastReadAt?.Add(RefreshInterval);

    /// <summary>Only https://github.com/ addresses may be opened from stage cards and bug links.</summary>
    public static bool IsGitHubUrl(string? url)
    {
        if (string.IsNullOrWhiteSpace(url)) return false;
        if (!Uri.TryCreate(url, UriKind.Absolute, out var uri)) return false;
        return uri.Scheme == Uri.UriSchemeHttps
            && uri.Host.Equals("github.com", StringComparison.OrdinalIgnoreCase)
            && uri.IsDefaultPort
            && string.IsNullOrEmpty(uri.UserInfo)
            && uri.AbsolutePath.StartsWith('/');
    }

    public static string? OpenBugsUrl(string nameWithOwner) =>
        IsValidRepo(nameWithOwner) ? $"https://github.com/{nameWithOwner}/issues?q=is%3Aissue+is%3Aopen+label%3Abug" : null;

    public static string FormatAge(DateTimeOffset at, DateTimeOffset now)
    {
        var elapsed = now - at;
        if (elapsed < TimeSpan.FromMinutes(1)) return "just now";
        if (elapsed < TimeSpan.FromHours(1))
        {
            var mins = (int)elapsed.TotalMinutes;
            return $"{mins} min ago";
        }
        if (elapsed < TimeSpan.FromDays(1))
        {
            var hours = (int)elapsed.TotalHours;
            return $"{hours} h ago";
        }
        var days = (int)elapsed.TotalDays;
        return days == 1 ? "1 day ago" : $"{days} days ago";
    }

    public static string FormatStale(DateTimeOffset lastUpdated, DateTimeOffset now)
    {
        var days = Math.Max(3, (int)(now - lastUpdated).TotalDays);
        return $"No update for {days} days";
    }

    /// <summary>Header status line: never claims "Read" when every repository failed.</summary>
    public static string HeaderStatus(bool loading, DateTimeOffset? lastAttemptAt, bool allFailed, DateTimeOffset now)
    {
        if (loading)
        {
            if (lastAttemptAt is null) return "Reading GitHub…";
            var verb = allFailed ? "tried" : "read";
            return $"Refreshing… ({verb} {FormatAge(lastAttemptAt.Value, now)})";
        }
        if (lastAttemptAt is null) return "";
        return (allFailed ? "Tried " : "Read ") + FormatAge(lastAttemptAt.Value, now);
    }

    /// <summary>Single-line error for a repository section, noting the age of cached data when shown.</summary>
    public static string RepoErrorLine(StageRepoSnapshot snap, DateTimeOffset now)
    {
        var err = snap.Error ?? "";
        if (snap.Data is not null && snap.ReadAt is { } readAt)
            return $"⚠ {err} — showing what was read {FormatAge(readAt, now)}";
        return "⚠ " + err;
    }

    /// <summary>Short single-line reason for a <c>gh</c> process failure.</summary>
    public static string GhProblem(int? exit, string stderr, bool timedOut = false)
    {
        if (timedOut) return "GitHub did not answer within 20 s";
        if (exit is null) return "gh is not installed or not on PATH";
        if (stderr.Contains("gh auth login", StringComparison.OrdinalIgnoreCase)
            || stderr.Contains("not logged", StringComparison.OrdinalIgnoreCase))
            return "Not logged in to GitHub (run gh auth login)";
        var first = FirstLine(stderr);
        if (first is null) return $"gh failed (exit {exit})";
        if (first.StartsWith("gh:", StringComparison.OrdinalIgnoreCase)) first = first[3..].TrimStart();
        return first.Length > 0 ? $"gh: {first}" : $"gh failed (exit {exit})";
    }

    internal static string? FirstLine(string text)
    {
        var first = text.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries).FirstOrDefault();
        if (string.IsNullOrEmpty(first)) return null;
        return first.Length > 140 ? first[..140] + "…" : first;
    }

    /// <summary>Builds the <c>gh api graphql</c> arguments using variables, never string-interpolating the query.</summary>
    public static IReadOnlyList<string> GraphQlArgs(string owner, string name) =>
        ["api", "graphql", "-f", "query=" + GraphQlQuery, "-f", "owner=" + owner, "-f", "name=" + name];

    /// <summary>Reads one repository from GitHub through <c>gh api graphql</c> (no window, 20 s limit).</summary>
    public static async Task<StageRepoResult> ReadRepositoryAsync(string repo, IReadOnlyDictionary<string, string> owners, CancellationToken ct = default)
    {
        if (!IsValidRepo(repo)) return new StageRepoResult(null, "Invalid repository name");
        var slash = repo.IndexOf('/');
        var owner = repo[..slash];
        var name = repo[(slash + 1)..];
        var info = new ProcessStartInfo("gh")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        foreach (var arg in GraphQlArgs(owner, name)) info.ArgumentList.Add(arg);

        ct.ThrowIfCancellationRequested();
        Process? process;
        try
        {
            process = Process.Start(info);
        }
        catch (Exception e) when (e is Win32Exception or InvalidOperationException or IOException)
        {
            return new StageRepoResult(null, GhProblem(null, e.Message));
        }
        if (process is null) return new StageRepoResult(null, GhProblem(null, ""));

        using (process)
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            // Stopped where the cancellation is asked for, as nothing goes on after it when reframe quits.
            using var stop = timeout.Token.Register(() => Stop(process));
            process.StandardInput.Close();
            var stdoutTask = ReadCappedAsync(process.StandardOutput, StdoutCap);
            var stderrTask = ReadCappedAsync(process.StandardError, StderrCap);
            timeout.CancelAfter(GhTimeout);
            try
            {
                await process.WaitForExitAsync(timeout.Token);
            }
            catch (OperationCanceledException)
            {
                if (ct.IsCancellationRequested) throw;
                return new StageRepoResult(null, GhProblem(null, "", timedOut: true));
            }
            var stdout = await stdoutTask;
            var stderr = await stderrTask;
            if (process.ExitCode != 0) return new StageRepoResult(null, GhProblem(process.ExitCode, stderr));
            return ParseGraphQl(repo, stdout, owners);
        }
    }

    static void Stop(Process process)
    {
        try
        {
            process.Kill(entireProcessTree: true);
        }
        catch (Exception e) when (e is InvalidOperationException or Win32Exception or AggregateException)
        {
            // It ended by itself.
        }
    }

    /// <summary>A file the host may replace meanwhile: reading it must not make that fail.</summary>
    internal static string ReadShared(string file)
    {
        using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        using var reader = new StreamReader(stream);
        return reader.ReadToEnd();
    }

    static async Task<string> ReadCappedAsync(StreamReader reader, int cap)
    {
        var sb = new StringBuilder();
        var buffer = new char[4096];
        int read;
        while ((read = await reader.ReadAsync(buffer, 0, buffer.Length)) > 0)
        {
            var room = cap - sb.Length;
            if (room <= 0) continue;
            sb.Append(buffer, 0, Math.Min(read, room));
        }
        return sb.ToString();
    }
}
