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
    /// <param name="home">Claude Code's home, whose session files are looked at.</param>
    /// <param name="code">The outcome's or the host's code.</param>
    /// <param name="operation">The operation's folder, where a deletion that stopped half way left its receipt.</param>
    /// <param name="process">The name of the process with this number, null when none runs.</param>
    public static RetireFailure Of(string? said, string action, string home, string? code = null, string? operation = null,
        Func<int, string?>? process = null)
    {
        said ??= "";
        process ??= ProcessName;
        if (code == "unavailable")
            return new(RetireProblem.Other, "The connection to Reframe's host broke off. The conversation may be gone or not: look in the list, then try again.");
        if (SessionPath().Match(said) is { Success: true } named) return SessionFile([Path.Combine(home, "sessions", named.Groups[1].Value + ".json")], process);
        if (code == "chat_active" || said.Contains("live registration", StringComparison.Ordinal))
            return new(RetireProblem.InUse, "The conversation is in use by a Claude Code that still runs. End it there, then try again.");
        if (HelperMissing().IsMatch(said)) return NoHelper;
        if (Held(said, operation) is { } held) return held;
        if (TimedOut().IsMatch(said))
            return new(RetireProblem.TimeLimit, "The helper took too long and was stopped by its time limit. What it had not reached is unchanged.");
        if (ParserText().IsMatch(said))
            // The helper stops at the first session file it cannot read, and does not say which.
            return Unreadable(home) is { Count: > 0 } files ? SessionFile(files, process)
                : new(RetireProblem.Other, "A history or session file of Claude Code could not be read, and it is not known which. "
                    + $"The conversation may not be {Done(action)} completely: look in the list, then try again.");
        if (said.Contains("changed after review", StringComparison.Ordinal))
            return new(RetireProblem.Other, $"The conversation changed while it was being {Done(action)}, so it was left alone. Try again.");
        if (said.Contains("one exact project history", StringComparison.Ordinal))
            return new(RetireProblem.Other, "Claude Code's folder has no history file of this conversation, or more than one, so it was left alone.");
        if (said.Contains("partial", StringComparison.Ordinal))
            return new(RetireProblem.Other, $"The conversation is only partly {Done(action)}, and it is not known what stopped it. What is done stays done: look in the list, then try again.");
        // Whatever else it said is not for reading: it is in the log.
        return new(RetireProblem.Other, $"The conversation could not be {Done(action)}: the thread-cleanup helper failed, and Reframe does not know this failure. "
            + "What the helper said is in Reframe's log.");
    }

    static string Done(string action) => action switch { "archive" => "archived", "restore" => "restored", _ => "deleted" };

    /// <summary>A file of the conversation that Reframe deletes itself (Gemini's).</summary>
    public static RetireFailure OfFile(string path, Exception error) => (error.HResult & 0xFFFF) is 32 or 33
        ? HeldBy(path, partial: true)
        : new(RetireProblem.Other, $"Its file {path} could not be deleted. Windows said: {error.Message}");

    /// <summary>What stays the same when the same thing goes wrong again: without folders, ids and counts.</summary>
    public string Key => Problem == RetireProblem.Other ? $"{Problem}: {Changing().Replace(Text, "#")}" : Problem.ToString();

    static RetireFailure SessionFile(IReadOnlyList<string> files, Func<int, string?> process)
    {
        var file = files[0];
        var running = int.TryParse(Path.GetFileNameWithoutExtension(file), out var pid) ? process(pid) : null;
        var more = files.Count > 1 ? $" {files.Count - 1} more there cannot be read either." : "";
        return new(RetireProblem.SessionFile,
            $"Claude Code's session file {file} cannot be read, so it is not known which conversations are in use, and none is archived or deleted. "
            + (running is null ? $"No process {pid} runs: the file was left behind and can be deleted."
                : $"Process {pid} ({running}) still runs: end it, or try again in a minute.")
            + more);
    }

    static RetireFailure? Held(string said, string? operation)
    {
        if (said.Contains("partial", StringComparison.Ordinal) && LockedIn(operation) is { } locked) return HeldBy(locked, partial: true);
        if (!Sharing().IsMatch(said)) return null;
        return HeldBy(QuotedPath().Match(said) is { Success: true } m ? m.Groups[1].Value.Replace(@"\\", @"\") : null, partial: false);
    }

    static RetireFailure HeldBy(string? path, bool partial) => new(RetireProblem.FileHeld,
        (path is null ? "A file of the conversation, or Claude Code's shared history," : $"The file {path}")
        + " is held open by another program (or Windows does not allow access to it)."
        + (partial ? " What was deleted before that stays deleted." : " Nothing was deleted.") + " Close that program, then try again.");

    /// <summary>The first file the helper found locked, from its receipt.</summary>
    static string? LockedIn(string? operation)
    {
        if (string.IsNullOrEmpty(operation)) return null;
        try
        {
            return ((JsonNode.Parse(File.ReadAllText(Path.Combine(operation, "retirement.json"))) as JsonObject)?["members"] as JsonArray)?
                .FirstOrDefault(m => (string?)m?["outcome"] == "locked")?["path"]?.GetValue<string>();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
        {
            return null;
        }
    }

    /// <summary>The session files that are no JSON object: what the helper cannot read.</summary>
    static List<string> Unreadable(string home)
    {
        var result = new List<string>();
        try
        {
            foreach (var file in Directory.EnumerateFiles(Path.Combine(home, "sessions"), "*.json").Order(StringComparer.OrdinalIgnoreCase))
                if (!Reads(file)) result.Add(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
        }
        return result;
    }

    static bool Reads(string file)
    {
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var bytes = new MemoryStream();
            stream.CopyTo(bytes);
            using var parsed = JsonDocument.Parse(bytes.ToArray());
            return parsed.RootElement.ValueKind == JsonValueKind.Object;
        }
        catch (FileNotFoundException)
        {
            return true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return false;
        }
    }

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

    [GeneratedRegex(@"sessions[\\/]+(\d+)\.json")]
    private static partial Regex SessionPath();

    [GeneratedRegex(@"thread-cleanup helper|transactional-cleanup filesystem runtime|exact-handle deletion runtime|pinned psutil|^spawn ")]
    private static partial Regex HelperMissing();

    /// <summary>By number: Windows' own words are in its language.</summary>
    [GeneratedRegex(@"\[WinError (5|32|33)\]|\[Errno 13\]")]
    private static partial Regex Sharing();

    [GeneratedRegex(@": '([A-Za-z]:[^']+)'")]
    private static partial Regex QuotedPath();

    [GeneratedRegex(@"timed out|time limit|TimeoutExpired", RegexOptions.IgnoreCase)]
    private static partial Regex TimedOut();

    /// <summary>Python's words for a file that is no JSON, no UTF-8 or no object, alone or at the end of a traceback.</summary>
    [GeneratedRegex(@"(^|: )(Expecting |Extra data|Unterminated string|Invalid (control|\\)|Unexpected UTF-8 BOM|'utf-8' codec|'\w+' object has no attribute)", RegexOptions.Multiline)]
    private static partial Regex ParserText();

    [GeneratedRegex(@"[A-Za-z]:[\\/][^\s'""]+|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}|\d+")]
    private static partial Regex Changing();
}
