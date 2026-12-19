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

    /// <summary>The title agy's /rename gave a conversation: the <c>title:"..."</c> field of its annotations file (protobuf
    /// text format, its escapes decoded), or null when it has none.</summary>
    public static string? Title(string conversationId, string? home = null)
    {
        if (!Guid.TryParse(conversationId, out _)) return null;
        var file = Path.Combine(home ?? Home(), "annotations", conversationId + ".pbtxt");
        string text;
        try
        {
            if (!File.Exists(file)) return null;
            text = File.ReadAllText(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
        return TitleOf(text);
    }

    /// <summary>The <c>title</c> field of an annotations file's text.</summary>
    public static string? TitleOf(string pbtxt)
    {
        var at = pbtxt.IndexOf("title:\"", StringComparison.Ordinal);
        if (at < 0 || (at > 0 && !char.IsWhiteSpace(pbtxt[at - 1]) && pbtxt[at - 1] != '{')) return null;
        var bytes = new List<byte>();
        for (var i = at + "title:\"".Length; i < pbtxt.Length; i++)
        {
            var c = pbtxt[i];
            if (c == '"') return System.Text.Encoding.UTF8.GetString([.. bytes]);
            if (c != '\\')
            {
                bytes.AddRange(System.Text.Encoding.UTF8.GetBytes(c.ToString()));
                continue;
            }
            if (++i >= pbtxt.Length) return null;
            var e = pbtxt[i];
            if (e is >= '0' and <= '7')
            {
                var value = 0;
                var digits = 0;
                for (; digits < 3 && i < pbtxt.Length && pbtxt[i] is >= '0' and <= '7'; digits++, i++) value = value * 8 + (pbtxt[i] - '0');
                i--;
                bytes.Add((byte)value);
                continue;
            }
            bytes.Add((byte)(e switch { 'n' => '\n', 't' => '\t', 'r' => '\r', _ => e }));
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
