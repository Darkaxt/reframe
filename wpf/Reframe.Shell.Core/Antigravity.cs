namespace Reframe.Shell.Core;

/// <summary>Google's Antigravity CLI (agy), which Gemini threads run: where it keeps its conversations. Only a deleted
/// thread's own conversation files are ever removed.</summary>
public static class Antigravity
{
    /// <summary>agy's home: <c>%USERPROFILE%\.gemini\antigravity-cli</c>.</summary>
    public static string Home() =>
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".gemini", "antigravity-cli");

    /// <summary>The transcript agy writes for a conversation, if it is there.</summary>
    public static string? TranscriptFile(string conversationId, string? home = null)
    {
        if (string.IsNullOrEmpty(conversationId) || conversationId.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0) return null;
        var file = Path.Combine(home ?? Home(), "brain", conversationId, ".system_generated", "logs", "transcript_full.jsonl");
        return File.Exists(file) ? file : null;
    }

    /// <summary>The last /rename typed in a conversation, from agy's input history (<c>history.jsonl</c>, its slash commands
    /// with their conversation): the name and when it was typed, or null. agy also writes titles of its own into the
    /// conversation's annotations, which are not renames, so those are not read. Only the file's last 256 KB are read.</summary>
    public static (string Title, DateTimeOffset At)? LastRename(string conversationId, string? home = null)
    {
        if (!Guid.TryParse(conversationId, out _)) return null;
        var file = Path.Combine(home ?? Home(), "history.jsonl");
        string text;
        bool whole;
        try
        {
            if (!File.Exists(file)) return null;
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            whole = stream.Length <= HistoryTail;
            if (!whole) stream.Seek(-HistoryTail, SeekOrigin.End);
            using var reader = new StreamReader(stream, System.Text.Encoding.UTF8);
            text = reader.ReadToEnd();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
        return LastRenameIn(text, conversationId, skipFirst: !whole);
    }

    const int HistoryTail = 256 * 1024;

    /// <summary><see cref="LastRename"/> over the history's text (its first line skipped when it may be cut).</summary>
    public static (string Title, DateTimeOffset At)? LastRenameIn(string history, string conversationId, bool skipFirst = false)
    {
        var lines = history.Split('\n');
        for (var i = lines.Length - 1; i >= (skipFirst ? 1 : 0); i--)
        {
            var line = lines[i].Trim();
            if (line.Length == 0 || !line.Contains("/rename", StringComparison.Ordinal)) continue;
            try
            {
                if (System.Text.Json.Nodes.JsonNode.Parse(line) is not System.Text.Json.Nodes.JsonObject entry) continue;
                if ((string?)entry["type"] != "slash_command" || (string?)entry["conversationId"] != conversationId) continue;
                if ((string?)entry["display"] is not { } display || !display.StartsWith("/rename ", StringComparison.Ordinal)) continue;
                if (entry["timestamp"]?.GetValue<long>() is not { } ms) continue;
                return (display["/rename ".Length..].Trim(), DateTimeOffset.FromUnixTimeMilliseconds(ms));
            }
            catch (Exception e) when (e is System.Text.Json.JsonException or InvalidOperationException or FormatException)
            {
            }
        }
        return null;
    }

    /// <summary>The files agy keeps for one conversation, those that exist: its brain folder (transcript, artifacts,
    /// scratch), its database with journal, its annotations and its presence lock. Nothing shared (history.jsonl,
    /// conversation_summaries.db, logs) is in it.</summary>
    public static IReadOnlyList<string> ConversationFiles(string conversationId, string? home = null)
    {
        if (!Guid.TryParse(conversationId, out _)) return [];
        var root = home ?? Home();
        var paths = new List<string> { Path.Combine(root, "brain", conversationId) };
        paths.AddRange(new[] { ".db", ".db-wal", ".db-shm" }.Select(s => Path.Combine(root, "conversations", conversationId + s)));
        paths.AddRange(new[] { ".pbtxt", ".pb" }.Select(s => Path.Combine(root, "annotations", conversationId + s)));
        paths.Add(Path.Combine(root, "presence", conversationId + ".lock"));
        return [.. paths.Where(p => Directory.Exists(p) || File.Exists(p))];
    }

    /// <summary>The conversations agy started for this one's work (its subagents: image generation, edits), and theirs:
    /// each opens with a system message from <c>sender=&lt;its parent's id&gt;</c>. Only their transcripts' first lines
    /// are read.</summary>
    public static IReadOnlyList<string> SubConversations(string conversationId, string? home = null)
    {
        var root = home ?? Home();
        var brain = Path.Combine(root, "brain");
        if (!Guid.TryParse(conversationId, out _) || !Directory.Exists(brain)) return [];
        var parents = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (var dir in Directory.EnumerateDirectories(brain))
        {
            var id = Path.GetFileName(dir);
            if (Guid.TryParse(id, out _) && StartedBy(id, root) is { Length: > 0 } parent) parents[id] = parent;
        }
        var found = new List<string>();
        var queue = new Queue<string>([conversationId]);
        while (queue.Count > 0)
        {
            var parent = queue.Dequeue();
            foreach (var (child, of) in parents)
                if (string.Equals(of, parent, StringComparison.OrdinalIgnoreCase) && !found.Contains(child, StringComparer.OrdinalIgnoreCase)
                    && !string.Equals(child, conversationId, StringComparison.OrdinalIgnoreCase))
                {
                    found.Add(child);
                    queue.Enqueue(child);
                }
        }
        return found;
    }

    /// <summary>The conversation that started this one (agy's subagent conversations open with a system message from
    /// <c>sender=&lt;its parent's id&gt;</c>): its id, "" for a conversation of its own, null while its transcript is not
    /// there yet (or not readable). Only the first line is read.</summary>
    public static string? StartedBy(string conversationId, string? home = null)
    {
        if (!Guid.TryParse(conversationId, out _)) return null;
        try
        {
            using var reader = new StreamReader(Path.Combine(home ?? Home(), "brain", conversationId, ".system_generated", "logs", "transcript_full.jsonl"));
            if (reader.ReadLine() is not { Length: > 0 } first) return null;
            return first.Contains("\"SYSTEM_MESSAGE\"", StringComparison.Ordinal)
                && System.Text.RegularExpressions.Regex.Match(first, "sender=([0-9a-fA-F-]{36})") is { Success: true } m ? m.Groups[1].Value : "";
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>Deletes a conversation's files (<see cref="ConversationFiles"/>) and those of its sub-conversations
    /// (<see cref="SubConversations"/>), except any in <paramref name="keep"/> (another thread's own): null when they are
    /// gone, else why not (a file agy still holds open, for one); what was deleted before that stays deleted.</summary>
    public static string? DeleteConversation(string conversationId, string? home = null, IReadOnlySet<string>? keep = null)
    {
        foreach (var sub in SubConversations(conversationId, home))
        {
            if (keep?.Contains(sub) == true) continue;
            if (DeleteFiles(sub, home) is { } failure) return failure;
        }
        return DeleteFiles(conversationId, home);
    }

    static string? DeleteFiles(string conversationId, string? home)
    {
        foreach (var path in ConversationFiles(conversationId, home))
        {
            try
            {
                if (Directory.Exists(path)) Directory.Delete(path, recursive: true);
                else File.Delete(path);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                return $"agy's file {path} could not be deleted: {e.Message}";
            }
        }
        return null;
    }
}
