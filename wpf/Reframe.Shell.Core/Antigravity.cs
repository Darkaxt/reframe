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

    /// <summary>Deletes a conversation's files (<see cref="ConversationFiles"/>): null when they are gone, else why not
    /// (a file agy still holds open, for one); what was deleted before that stays deleted.</summary>
    public static string? DeleteConversation(string conversationId, string? home = null)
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
