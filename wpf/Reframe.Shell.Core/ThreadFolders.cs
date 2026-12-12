using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Which folder a thread works in: whether a folder is one its client already trusts (so a thread started there
/// does not stop at Claude Code's or agy's workspace prompt), and moving a Claude conversation's files to another folder's
/// project, as Claude Code keeps them (projects/&lt;folder with every other character than letters and digits as -&gt;).</summary>
public static class ThreadFolders
{
    /// <summary>The name of Claude Code's project folder for a working folder.</summary>
    public static string ProjectName(string cwd) => Regex.Replace(cwd, "[^A-Za-z0-9]", "-");

    static string Normal(string folder) => Path.TrimEndingDirectorySeparator(folder.Replace('/', '\\'));

    public static bool SameFolder(string? a, string? b) =>
        !string.IsNullOrEmpty(a) && !string.IsNullOrEmpty(b) && string.Equals(Normal(a), Normal(b), StringComparison.OrdinalIgnoreCase);

    /// <summary>Whether Claude Code's settings (.claude.json's text) say the user trusted the folder: its project entry's
    /// hasTrustDialogAccepted. Nothing else of the file is read.</summary>
    public static bool ClaudeTrusts(string? claudeJson, string folder)
    {
        if (string.IsNullOrEmpty(claudeJson)) return false;
        try
        {
            if (JsonNode.Parse(claudeJson)?["projects"] is not JsonObject projects) return false;
            return projects.Any(p => SameFolder(p.Key, folder) && p.Value?["hasTrustDialogAccepted"] is JsonValue v && v.TryGetValue<bool>(out var trusted) && trusted);
        }
        catch (Exception e) when (e is JsonException or InvalidOperationException)
        {
            return false;
        }
    }

    /// <summary>Claude Code's settings file beside its home (~/.claude.json for ~/.claude; inside a home set with
    /// CLAUDE_CONFIG_DIR).</summary>
    public static string ClaudeJsonPath(string home) =>
        string.Equals(Path.GetFileName(Path.TrimEndingDirectorySeparator(home)), ".claude", StringComparison.OrdinalIgnoreCase) && Path.GetDirectoryName(Path.TrimEndingDirectorySeparator(home)) is { } parent
            ? Path.Combine(parent, ".claude.json")
            : Path.Combine(home, ".claude.json");

    /// <summary>Whether a thread of that provider starts in the folder without a trust prompt: the folder exists, and a
    /// thread of the same client (Claude Code for Claude and ChatGPT, agy for Gemini) already runs or ran there, or, for
    /// Claude Code, the user trusted it.</summary>
    public static bool Trusted(string provider, string folder, IEnumerable<SessionRecord> threads, string? claudeJson)
    {
        if (string.IsNullOrWhiteSpace(folder) || !Path.IsPathFullyQualified(folder) || !Directory.Exists(folder)) return false;
        var gemini = provider == "gemini";
        if (threads.Any(r => (r.Launch.Provider == "gemini") == gemini && SameFolder(r.Cwd, folder))) return true;
        return !gemini && ClaudeTrusts(claudeJson, folder);
    }

    /// <summary>Moves a Claude conversation (its transcript and its session folder: subagents, tool results, what Reframe
    /// moved out of it) to the project of another folder. Null when moved, else why not; nothing is moved then.</summary>
    public static string? MoveConversation(string home, string claudeSessionId, string folder)
    {
        if (string.IsNullOrEmpty(claudeSessionId) || claudeSessionId.IndexOfAny(['/', '\\', '.']) >= 0) return "the thread has no conversation";
        if (ClaudeRegistry.TranscriptFile(home, claudeSessionId) is not { } transcript) return "its transcript was not found";
        var from = Path.GetDirectoryName(transcript)!;
        var name = ProjectName(Path.TrimEndingDirectorySeparator(folder));
        // Claude Code shortens longer names with a hash of its own: not guessed here.
        if (name.Length > 200) return "the folder's path is too long";
        var to = Path.Combine(home, "projects", name);
        if (string.Equals(Path.GetFullPath(from), Path.GetFullPath(to), StringComparison.OrdinalIgnoreCase)) return null;
        var session = Path.Combine(from, claudeSessionId);
        var targetFile = Path.Combine(to, claudeSessionId + ".jsonl");
        var targetSession = Path.Combine(to, claudeSessionId);
        if (File.Exists(targetFile) || Directory.Exists(targetSession)) return "that folder's project already has this conversation";
        try
        {
            Directory.CreateDirectory(to);
            File.Move(transcript, targetFile);
            try
            {
                if (Directory.Exists(session)) Directory.Move(session, targetSession);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // The two stay together: the transcript goes back.
                File.Move(targetFile, transcript);
                return $"its session folder could not be moved: {e.Message}";
            }
            return null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return $"its transcript could not be moved: {e.Message}";
        }
    }
}
