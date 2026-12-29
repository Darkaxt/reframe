using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>Forking a thread at a point of the conversation: a new session whose history is the old transcript up to that point.
/// The old transcript is only read, line by line; its start is written as the new session's own transcript, each message with
/// where it was copied from, as Claude Code's own /branch writes it: its use is the old session's.</summary>
public static partial class TranscriptFork
{
    /// <param name="Message">The message's line, as the conversation shows it: the last one written under its id.</param>
    /// <param name="Speaks">Whether anything was said up to there: without it there is nothing to resume.</param>
    public sealed record Made(byte[] Message, bool Speaks);

    /// <summary>Writes the lines up to the message with <paramref name="uuid"/> (before it, or including it) to
    /// <paramref name="output"/> as the new session's, without a last answer that asks for a tool result they do not have. Null
    /// when the message is not found.</summary>
    public static Made? Write(Func<Stream> open, string uuid, bool before, string oldSessionId, string newSessionId, Stream output)
    {
        var name = Encoding.UTF8.GetBytes(uuid);
        var (place, message) = (-1L, Array.Empty<byte>());
        using (var stream = open())
            TranscriptReader.Scan(stream, 0, long.MaxValue, (at, line) =>
            {
                if (line.IndexOf(name) < 0 || Field(line, "uuid"u8) != uuid) return;
                if (place < 0) place = at;
                message = line.ToArray();
            });
        if (place < 0) return null;
        var (from, to) = (Encoding.UTF8.GetBytes(oldSessionId), Encoding.UTF8.GetBytes(newSessionId));
        var spoke = long.MaxValue;
        var results = new HashSet<string>();
        // The calls at the end, with where their line starts: one without its result cannot be resumed.
        var last = new List<(long At, List<string> Calls)>();
        void Keep(ReadOnlySpan<byte> line)
        {
            var at = output.Position;
            var type = spoke == long.MaxValue || line.IndexOf("\"tool_use\""u8) >= 0 ? Field(line, "type"u8) : null;
            if (spoke == long.MaxValue && type is "user" or "assistant") spoke = at;
            if (line.IndexOf("\"tool_result\""u8) >= 0) results.UnionWith(ToolIds(line, "tool_result", "tool_use_id"));
            if (type == "assistant" && ToolIds(line, "tool_use", "id") is { Count: > 0 } calls) last.Add((at, calls));
            else last.Clear();
            Write(output, line, from, to);
        }
        using (var stream = open()) TranscriptReader.Scan(stream, 0, place, (_, line) => Keep(line));
        if (!before) Keep(message);
        for (; last.Count > 0 && last[^1].Calls.Exists(id => !results.Contains(id)); last.RemoveAt(last.Count - 1)) output.SetLength(last[^1].At);
        return new Made(message, spoke < output.Length);
    }

    /// <summary>The line with its own session id replaced (what the messages say stays, also where they name the old one), and a
    /// message's with <c>forkedFrom</c>; one copied into the old session keeps its first origin.</summary>
    static void Write(Stream output, ReadOnlySpan<byte> line, byte[] from, byte[] to)
    {
        Range? session = Place(line, "sessionId"u8) is { } own && line[own].SequenceEqual(from) ? own : null;
        var end = line.LastIndexOf((byte)'}');
        ReadOnlySpan<byte> rest = default;
        byte[] origin = [];
        if (end > 0 && Field(line, "uuid"u8) is { } message && Value(line, "forkedFrom"u8) is null)
        {
            origin = JsonSerializer.SerializeToUtf8Bytes(new Dictionary<string, string> { ["sessionId"] = Encoding.UTF8.GetString(from), ["messageUuid"] = message });
            rest = line[end..];
            line = line[..end];
        }
        if (session is { } at)
        {
            output.Write(line[..at.Start]);
            output.Write(to);
            output.Write(line[at.End..]);
        }
        else output.Write(line);
        if (origin.Length > 0)
        {
            output.Write(",\"forkedFrom\":"u8);
            output.Write(origin);
            output.Write(rest);
        }
        output.WriteByte((byte)'\n');
    }

    /// <summary>What you wrote in the message, to edit and send again: its text, with each picture's file in the place of its mark,
    /// and those files. <paramref name="save"/> makes a file of a picture the transcript holds itself.</summary>
    public static (string Text, IReadOnlyList<string> Files) Again(byte[] message, Func<ChatPicture, string?> save)
    {
        var model = new TranscriptModel();
        model.Append([Encoding.UTF8.GetString(message)]);
        if (model.Items.OfType<UserMessageItem>().FirstOrDefault() is not { } said) return ("", []);
        var text = ClientCommand.Parse(said.Text)?.Text ?? PastedText.Plain(said.Text);
        List<string> files = [.. said.Images.Select(p => p.File ?? save(p)).OfType<string>()];
        if (said.Images.Count > 0) text = string.Join('\n', text.Split('\n').Where(l => l.Trim() != "[image]")).Trim();
        var left = new Queue<string>(files.Select(f => f.Contains(' ') ? $"\"{f}\"" : f));
        if (left.Count > 0) text = Mark().Replace(text, mark => left.Count > 0 ? left.Dequeue() : mark.Value);
        return (string.Join(' ', new[] { text }.Concat(left).Where(t => t.Length > 0)), files);
    }

    [GeneratedRegex(@"\[Image #\d+\]")] private static partial Regex Mark();

    /// <summary>One of the line's own values: its kind, where it is, and whether it is a text written with escapes. Null when it has
    /// none.</summary>
    static (JsonTokenType Kind, Range At, bool Escaped)? Value(ReadOnlySpan<byte> line, ReadOnlySpan<byte> name)
    {
        try
        {
            var reader = new Utf8JsonReader(line);
            if (!reader.Read() || reader.TokenType != JsonTokenType.StartObject) return null;
            while (reader.Read() && reader.TokenType == JsonTokenType.PropertyName)
            {
                var found = reader.ValueTextEquals(name);
                reader.Read();
                if (found) return (reader.TokenType, new Range((int)reader.TokenStartIndex, (int)reader.BytesConsumed), reader.ValueIsEscaped);
                reader.Skip();
            }
        }
        catch (JsonException) { }
        return null;
    }

    /// <summary>Where the text of one of the line's own values is, without its quotes. Null when it has none, or one written
    /// with escapes.</summary>
    static Range? Place(ReadOnlySpan<byte> line, ReadOnlySpan<byte> name) =>
        Value(line, name) is (JsonTokenType.String, var at, false) ? new Range(at.Start.Value + 1, at.End.Value - 1) : null;

    static string? Field(ReadOnlySpan<byte> line, ReadOnlySpan<byte> name) => Place(line, name) is { } at ? Encoding.UTF8.GetString(line[at]) : null;

    static List<string> ToolIds(ReadOnlySpan<byte> line, string blockType, string idField)
    {
        var ids = new List<string>();
        try
        {
            var reader = new Utf8JsonReader(line);
            using var doc = JsonDocument.ParseValue(ref reader);
            if (doc.RootElement.ValueKind == JsonValueKind.Object && doc.RootElement.TryGetProperty("message", out var m) && m.ValueKind == JsonValueKind.Object
                && m.TryGetProperty("content", out var c) && c.ValueKind == JsonValueKind.Array)
                foreach (var block in c.EnumerateArray())
                    if (block.ValueKind == JsonValueKind.Object && block.TryGetProperty("type", out var t) && t.ValueKind == JsonValueKind.String && t.GetString() == blockType
                        && block.TryGetProperty(idField, out var id) && id.ValueKind == JsonValueKind.String) ids.Add(id.GetString()!);
        }
        catch (JsonException) { }
        return ids;
    }
}
