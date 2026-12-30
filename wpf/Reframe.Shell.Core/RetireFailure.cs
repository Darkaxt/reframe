using System.Diagnostics;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Why a conversation could not be archived, deleted or restored, as far as Reframe knows it.</summary>
public enum RetireProblem { SessionFile, InUse, FileHeld, Helper, TimeLimit, Other }

/// <summary>The reason of a failed archive, delete or restore in plain words: the one place that makes this text, for the window
/// and for the threads that ask. The helper's own words (a parser's, Python's) go in the log.</summary>
public sealed partial record RetireFailure(RetireProblem Problem, string Text)
{
    public static readonly RetireFailure NoHelper = new(RetireProblem.Helper,
        "The thread-cleanup helper that archives and deletes conversations is missing, or it is not the version Reframe was set up with (its hash does not fit). "
        + "Nothing was changed. Reframe's installation has to be repaired.");

    public static readonly RetireFailure Waited = new(RetireProblem.TimeLimit,
        "Another archive or delete was still running after 5 minutes. Nothing was changed.");

    /// <param name="said">The helper's or the host's error, as it came.</param>
    /// <param name="action">"archive", "delete" or "restore".</param>
    /// <param name="code">The outcome's or the host's code.</param>
    /// <param name="operation">The operation's folder, where a deletion that did not get through left its receipt.</param>
    /// <param name="process">The name of the process with this number, null when none runs.</param>
    public static RetireFailure Of(string? said, string action, string? code = null, string? operation = null,
        Func<int, string?>? process = null)
    {
        said ??= "";
        process ??= ProcessName;
        if (code == "unavailable")
            return new(RetireProblem.Other, "The connection to Reframe's host broke off. The conversation may be gone or not: look in the list, then try again.");
        // Both name what stopped it further back, in the receipt.
        if (said.Contains("retirement is partial", StringComparison.Ordinal) || said.Contains("Deletion is partial", StringComparison.Ordinal))
            return Partial(operation, action);
        if (SessionFileNamed().Match(said) is { Success: true } named) return SessionFile(named.Groups[2].Value.Trim(), named.Groups[1].Value == "Contradictory", process);
        if (code == "chat_active" || said.Contains("live registration", StringComparison.Ordinal))
            return new(RetireProblem.InUse, "The conversation is in use by a Claude Code that still runs. End it there, then try again.");
        if (HelperMissing().IsMatch(said)) return NoHelper;
        if (said.Contains("process cannot be inspected", StringComparison.Ordinal))
            return new(RetireProblem.Other, "A Claude Code or Node process runs that Windows does not let Reframe look at, so it is not known which conversations are in use. "
                + "Nothing was changed. End that process, then try again.");
        if (Unseen().Match(said) is { Success: true } unseen)
            return new(RetireProblem.Other, $"Windows does not let Reframe look at {unseen.Groups[1].Value.Trim()}, so nothing was changed. Try again; if it stays so, check who may open it.");
        if (Sharing().IsMatch(said)) return HeldBy(QuotedPath().Match(said) is { Success: true } m ? m.Groups[1].Value.Replace(@"\\", @"\") : null, "Nothing was deleted.");
        if (TimedOut().IsMatch(said))
            return new(RetireProblem.TimeLimit, "The helper took too long and was stopped by its time limit. What it had not reached is unchanged.");
        if (Damaged(said))
            // Read before anything is removed, but after a restore put the files back.
            return new(RetireProblem.Other, "Claude Code's shared history (history.jsonl, or sessions-index.json in the project's folder) is damaged or has a form that is not known. "
                + (action == "restore" ? "The conversation's files may be back already; its entry in there is not." : "The conversation is unchanged.")
                + " That file has to be put right first.");
        if (said.Contains("changed after review", StringComparison.Ordinal))
            return new(RetireProblem.Other, $"The conversation changed while it was being {Done(action)}, so it was left alone. Try again.");
        if (said.Contains("one exact project history", StringComparison.Ordinal))
            return new(RetireProblem.Other, "Claude Code's folder has no history file of this conversation, or more than one, so it was left alone.");
        // Whatever else it said is not for reading: it is in the log.
        return new(RetireProblem.Other, $"The conversation could not be {Done(action)}: the thread-cleanup helper failed, and Reframe does not know this failure. "
            + "What the helper said is in Reframe's log.");
    }

    static string Done(string action) => action switch { "archive" => "archived", "restore" => "restored", _ => "deleted" };

    /// <summary>A file of the conversation that Reframe deletes itself (Gemini's).</summary>
    public static RetireFailure OfFile(string path, Exception error) => (error.HResult & 0xFFFF) is 32 or 33
        ? HeldBy(path, "What was deleted before that stays deleted.")
        : new(RetireProblem.Other, $"Its file {path} could not be deleted. Windows said: {error.Message}");

    /// <summary>What stays the same when the same thing goes wrong again: without folders, ids and counts.</summary>
    public string Key => Problem == RetireProblem.Other ? $"{Problem}: {Changing().Replace(Text, "#")}" : Problem.ToString();

    static RetireFailure SessionFile(string file, bool contradicts, Func<int, string?> process)
    {
        const string unknown = "so it is not known which conversations are in use, and nothing was changed. ";
        var named = int.TryParse(Path.GetFileNameWithoutExtension(file), out var number) ? number : (int?)null;
        if (contradicts)
            return new(RetireProblem.SessionFile, $"Claude Code's session file {file} is named after one process and names another one inside, {unknown}"
                + (named is { } own && process(own) is { } name ? $"Process {own} ({name}) still runs: end it, then try again." : "Its process has ended since: try again."));
        var (held, inside) = Look(file);
        string advice;
        if (new[] { named, inside }.OfType<int>().Select(pid => (Pid: pid, Name: process(pid))).FirstOrDefault(p => p.Name is not null) is { Name: { } running } live)
            advice = $"Process {live.Pid} ({running}) still runs: end it, or try again in a minute.";
        else if (held) advice = "Another program holds it open, or Windows does not allow access to it. Close that program, then try again.";
        else if (named is null) advice = "Its name says no process, so it stays in the way: delete it if Claude Code does not need it, then try again.";
        else advice = "Its process has ended since: try again.";
        return new(RetireProblem.SessionFile, $"Claude Code's session file {file} cannot be read, {unknown}{advice}");
    }

    /// <summary>Whether a session file cannot be opened, and the process named inside it, which may run while the one in its name does not.</summary>
    static (bool Held, int? Process) Look(string file)
    {
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var parsed = JsonDocument.Parse(stream);
            return (false, parsed.RootElement.ValueKind == JsonValueKind.Object && parsed.RootElement.TryGetProperty("pid", out var pid)
                && pid.ValueKind == JsonValueKind.Number && pid.TryGetInt32(out var number) ? number : null);
        }
        catch (Exception e) when (e is JsonException or FileNotFoundException or DirectoryNotFoundException)
        {
            return (false, null);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return (true, null);
        }
    }

    static RetireFailure HeldBy(string? path, string done) => new(RetireProblem.FileHeld,
        (path is null ? "A file of the conversation, or Claude Code's shared history," : $"The file {path}")
        + $" is held open by another program (or Windows does not allow access to it). {done} Close that program, then try again.");

    /// <summary>A deletion that changed something and did not get through: what stopped it and what is gone, both from its receipt.</summary>
    static RetireFailure Partial(string? operation, string action)
    {
        var archive = action == "archive";
        try
        {
            if (operation is { Length: > 0 } && JsonNode.Parse(File.ReadAllText(Path.Combine(operation, "retirement.json"))) is JsonObject receipt)
            {
                static List<(string Path, string Outcome)> Members(JsonNode? list) =>
                    [.. (list as JsonArray ?? []).OfType<JsonObject>().Select(m => ((string?)m["path"] ?? "", (string?)m["outcome"] ?? ""))];
                var members = Members(receipt["members"]);
                var errors = (receipt["post_delete_errors"] as JsonArray ?? []).OfType<JsonObject>()
                    .Select(e => (Step: (string?)e["step"] ?? "", Said: (string?)e["error"] ?? "")).ToList();
                var lines = (receipt["indexes"] as JsonArray ?? []).Any(i => (int?)i?["removed_entries"] > 0);
                var done = Gone(members, lines, (string?)receipt["thread_id"] ?? "") + (archive ? " Its complete ZIP was made and checked before that, and is kept." : "");
                const string index = "prune_index:";
                if (errors.FirstOrDefault(e => e.Step.StartsWith(index, StringComparison.Ordinal)) is { Step: { } step } first)
                {
                    var file = step[index.Length..];
                    return Sharing().IsMatch(first.Said) ? HeldBy(file, done)
                        : new(RetireProblem.Other, $"Claude Code's shared history {file} " + (Damaged(first.Said) ? "is damaged or has a form that is not known." : "could not be changed.")
                            + $" {done} That file has to be put right first.");
                }
                // A folder that is not empty mostly has the file in it that stopped it.
                var stopped = members.Where(m => m.Outcome is not ("deleted" or "already_missing")).OrderBy(m => m.Outcome == "not_empty").FirstOrDefault();
                var said = errors.FirstOrDefault(e => e.Step.EndsWith(":" + stopped.Path, StringComparison.Ordinal)).Said ?? "";
                if (stopped.Outcome == "locked" || stopped.Outcome == "error" && Sharing().IsMatch(said)) return HeldBy(stopped.Path, done);
                if (stopped.Outcome is { Length: > 0 })
                    return new(RetireProblem.Other, stopped.Outcome switch
                    {
                        "modified_after_review" or "replaced_after_scan" => $"{stopped.Path} changed while the conversation was being deleted, so it was left alone.",
                        "not_empty" => $"Something new came into the folder {stopped.Path} while the conversation was being deleted, so it was left alone.",
                        "protected" => $"{stopped.Path} is a link, or lies on a drive where files are not deleted this way, so it was left alone.",
                        _ => $"{stopped.Path} could not be deleted; what was said about it is in the file retirement.json in {operation}.",
                    } + $" {done} Look in the list, then try again.");
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
        {
        }
        return new(RetireProblem.Other, $"The conversation is only partly {Done(action)}, and it is not known what stopped it. What is done stays done: look in the list, then try again.");
    }

    /// <summary>What is gone already: the conversation's lines in the shared history go first, then its files.</summary>
    static string Gone(IReadOnlyList<(string Path, string Outcome)> members, bool lines, string id)
    {
        static bool Is((string Path, string Outcome) m) => m.Outcome is "deleted" or "already_missing";
        if (!members.Any(Is)) return lines ? "Its lines in Claude Code's shared history are gone already; its own files are all still there." : "Nothing was deleted.";
        var left = members.Count(m => !Is(m));
        return members.Any(m => Is(m) && string.Equals(Path.GetFileName(m.Path), id + ".jsonl", StringComparison.OrdinalIgnoreCase))
            ? $"The conversation itself is deleted already; {left} of its {members.Count} files and folders are left."
            : $"The conversation itself is still there, but {members.Count - left} of its {members.Count} files and folders are deleted already.";
    }

    static bool Damaged(string said) => !said.Contains("Traceback", StringComparison.Ordinal) && (ParserText().IsMatch(said) || UnknownForm().IsMatch(said));

    static string? ProcessName(int pid)
    {
        try
        {
            using var process = Process.GetProcessById(pid);
            return process.HasExited ? null : process.ProcessName;
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException)
        {
            return null;
        }
        catch (System.ComponentModel.Win32Exception)
        {
            // It runs, and may not be looked at.
            return "another user's";
        }
    }

    /// <summary>What the helper says of a session file it cannot do without: one it cannot read whose process runs, or two processes in one.</summary>
    [GeneratedRegex(@"(Unreadable|Contradictory) live Claude session registration: ([^\r\n]+)")]
    private static partial Regex SessionFileNamed();

    [GeneratedRegex(@"Cannot (?:inspect path metadata|list directory): ([^\r\n]+)")]
    private static partial Regex Unseen();

    [GeneratedRegex(@"thread-cleanup helper|transactional-cleanup filesystem runtime|exact-handle deletion runtime|pinned psutil|^spawn ")]
    private static partial Regex HelperMissing();

    /// <summary>By number: Windows' own words are in its language.</summary>
    [GeneratedRegex(@"\[WinError (5|32|33)\]|\[Errno 13\]")]
    private static partial Regex Sharing();

    [GeneratedRegex(@": '([A-Za-z]:[^']+)'")]
    private static partial Regex QuotedPath();

    [GeneratedRegex(@"timed out|time limit|TimeoutExpired", RegexOptions.IgnoreCase)]
    private static partial Regex TimedOut();

    /// <summary>Python's words for a file that is no JSON, no UTF-8 or no object.</summary>
    [GeneratedRegex(@"^(Expecting |Extra data|Unterminated string|Invalid (control|\\)|Unexpected UTF-8 BOM|'utf-8' codec|'\w+' object has no attribute)")]
    private static partial Regex ParserText();

    [GeneratedRegex(@"^(Unsupported (Claude session-index format|shared (history format|session index)|restore index format)|Unexpected blank/shared history format)")]
    private static partial Regex UnknownForm();

    [GeneratedRegex(@"[A-Za-z]:[\\/][^\s'""]+|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}|\d+")]
    private static partial Regex Changing();
}
