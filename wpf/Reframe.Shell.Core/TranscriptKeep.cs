using System.Collections;
using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>
/// Which lines before a transcript's last compaction Claude Code still needs, by the rule of its own transcript
/// garbage collector (2.1.322, <c>performCompactTranscript</c>; off by default). Everything else there is never read
/// again by Claude Code: a resume starts from the last compaction, and /rewind uses only the file history of the
/// messages it loaded. What stays:
/// <list type="bullet">
/// <item>the messages the compaction preserved (<c>compactMetadata.preservedMessages.uuids</c>, or the
/// <c>preservedSegment</c> walked from its tail to its head) and their file-history lines;</item>
/// <item>every message line that is the parent of a message line after the compaction;</item>
/// <item>of the "latest wins" lines (titles, tags, modes, the session's owner …), the newest per key;</item>
/// <item>every line of a type not known here, and every line that is not JSON.</item>
/// </list>
/// When a preserved message cannot be found the plan is not made (Claude Code gives up the same way), and nothing goes.
/// </summary>
public static class TranscriptKeep
{
    static readonly HashSet<string> Messages = new(StringComparer.Ordinal) { "user", "assistant", "system", "attachment" };
    static readonly HashSet<string> FileHistory = new(StringComparer.Ordinal) { "file-history-snapshot", "file-history-delta" };
    /// <summary>Lines Claude Code drops before the last compaction whatever they hold.</summary>
    static readonly HashSet<string> Cleared = new(StringComparer.Ordinal)
    {
        "progress", "last-prompt", "continued-in", "resume-head-vouch", "api-request", "api-request-shape", "api-request-blob",
    };
    /// <summary>Lines of which only the newest per key counts (<c>type:sessionId</c>, <c>summary:leafUuid</c>).</summary>
    static readonly HashSet<string> Latest = new(StringComparer.Ordinal)
    {
        "summary", "custom-title", "ai-title", "tag", "relocated", "agent-name", "agent-color", "agent-setting", "pr-link",
        "ended-by-model", "bridge-session", "history-suppression", "attribution-snapshot", "mode", "permission-mode",
        "isolation-latch", "session-owner", "dev-mods", "atis-latch", "tools-used", "worktree-state", "cost-state",
        "queue-operation", "observer-ref", "artifact-autoreact-ledger", "repl-mode",
    };

    /// <summary>For each line before <paramref name="boundary"/> (its byte offset: the last compaction's line), whether it
    /// may leave the transcript; null when nothing may (no compaction there, or a preserved message is missing).</summary>
    public static BitArray? Plan(string transcript, long boundary)
    {
        var parents = new Dictionary<string, string?>(StringComparer.Ordinal);
        var latest = new Dictionary<string, int>(StringComparer.Ordinal);
        var kinds = new List<Kind>();
        var after = new HashSet<string>(StringComparer.Ordinal);
        JsonElement? meta = null;
        using (var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20))
        {
            long position = 0;
            var n = 0;
            foreach (var line in TranscriptLines.Of(input))
            {
                var before = position < boundary;
                var at = position;
                position += line.Length;
                var (type, uuid, parent, key, root) = Read(line, at == boundary);
                if (at == boundary && root is { } b && b.TryGetProperty("compactMetadata", out var m) && m.ValueKind == JsonValueKind.Object) meta = m.Clone();
                if (before)
                {
                    kinds.Add(type is null ? Kind.Keep : Messages.Contains(type) ? Kind.Message : FileHistory.Contains(type) ? Kind.FileHistory
                        : Cleared.Contains(type) ? Kind.Cleared : Latest.Contains(type) ? Kind.Latest : Kind.Keep);
                    if (type is not null && Messages.Contains(type) && uuid is not null) parents[uuid] = parent;
                }
                else if (type is not null && Messages.Contains(type) && parent is not null) after.Add(parent);
                if (type is not null && Latest.Contains(type) && key is not null) latest[key] = n;
                n++;
            }
        }
        var keep = new HashSet<string>(StringComparer.Ordinal);
        if (meta is { } metadata)
        {
            if (metadata.TryGetProperty("preservedMessages", out var preserved) && preserved.ValueKind == JsonValueKind.Object)
            {
                if (preserved.TryGetProperty("uuids", out var uuids) && uuids.ValueKind == JsonValueKind.Array)
                    foreach (var u in uuids.EnumerateArray())
                    {
                        if (u.GetString() is not { } id || !parents.ContainsKey(id)) return null;
                        keep.Add(id);
                    }
            }
            else if (metadata.TryGetProperty("preservedSegment", out var segment) && segment.ValueKind == JsonValueKind.Object)
            {
                var head = Str(segment, "headUuid");
                var walk = Str(segment, "tailUuid");
                while (true)
                {
                    if (walk is null || !parents.TryGetValue(walk, out var up) || !keep.Add(walk)) return null;
                    if (walk == head) break;
                    walk = up;
                }
            }
        }
        foreach (var parent in after)
            if (parents.ContainsKey(parent)) keep.Add(parent);
        var newest = new HashSet<int>(latest.Values);

        // The second look decides each line: messages and file history by uuid, the rest by type.
        var plan = new BitArray(kinds.Count);
        using (var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20))
        {
            var n = 0;
            foreach (var line in TranscriptLines.Of(input))
            {
                if (n >= kinds.Count) break;
                plan[n] = kinds[n] switch
                {
                    Kind.Cleared => true,
                    Kind.Latest => !newest.Contains(n),
                    Kind.Message => Read(line, false).Uuid is { } u && !keep.Contains(u),
                    Kind.FileHistory => MessageId(line) is not { } id || !keep.Contains(id),
                    _ => false,
                };
                n++;
            }
        }
        return plan;
    }

    enum Kind { Keep, Message, FileHistory, Cleared, Latest }

    static (string? Type, string? Uuid, string? Parent, string? Key, JsonElement? Root) Read(byte[] line, bool clone)
    {
        try
        {
            using var doc = JsonDocument.Parse(line.AsMemory(0, TranscriptLines.Trimmed(line)));
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object) return default;
            var type = Str(root, "type");
            // An invalid cost-state line is never dropped by Claude Code: kept as a line of no known type.
            if (type == "cost-state" && !root.TryGetProperty("sessionId", out _)) type = "(invalid cost-state)";
            var key = type is null ? null : type == "summary" ? $"summary:{Str(root, "leafUuid")}" : $"{type}:{Str(root, "sessionId")}";
            return (type, Str(root, "uuid"), Str(root, "parentUuid"), key, clone ? root.Clone() : null);
        }
        catch (JsonException)
        {
            return default;
        }
    }

    static string? MessageId(byte[] line)
    {
        try
        {
            using var doc = JsonDocument.Parse(line.AsMemory(0, TranscriptLines.Trimmed(line)));
            return doc.RootElement.ValueKind == JsonValueKind.Object ? Str(doc.RootElement, "messageId") : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    static string? Str(JsonElement e, string name) =>
        e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;
}

/// <summary>A transcript's lines as they are (each with its line ending; the last may have none).</summary>
public static class TranscriptLines
{
    public static IEnumerable<byte[]> Of(Stream stream)
    {
        var buffer = new byte[1 << 20];
        var pending = new MemoryStream();
        int read;
        while ((read = stream.Read(buffer, 0, buffer.Length)) > 0)
        {
            var start = 0;
            for (var i = 0; i < read; i++)
            {
                if (buffer[i] != (byte)'\n') continue;
                pending.Write(buffer, start, i + 1 - start);
                yield return pending.ToArray();
                pending.SetLength(0);
                start = i + 1;
            }
            pending.Write(buffer, start, read - start);
        }
        if (pending.Length > 0) yield return pending.ToArray();
    }

    /// <summary>The length of a line without its line ending.</summary>
    public static int Trimmed(byte[] line)
    {
        var n = line.Length;
        while (n > 0 && line[n - 1] is 10 or 13) n--;
        return n;
    }
}
