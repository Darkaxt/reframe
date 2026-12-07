using System.Security.Cryptography;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>What moving a transcript's images out did.</summary>
public sealed record ImagesMoved(int Images, int Files, long BytesBefore, long BytesAfter, int LinesChanged);

/// <summary>
/// Moves the images of a Claude Code transcript out of it, into the thread's own session folder
/// (<c>projects/&lt;project&gt;/&lt;session&gt;/images</c>, beside its subagents and tool results, so archiving or
/// deleting the thread takes them too). Each image is written once, named by its content's hash: the copy the model
/// got (a tool result's image block) and Claude Code's display copy of it (<c>toolUseResult</c>) share one file.
/// Only the part before the last compaction is changed, which a resume never sends to the model; an image block there
/// becomes a text block naming the file, a display copy's base64 becomes <c>reframe-image:&lt;file&gt;</c>. Images the
/// user pasted stay (the chat view shows them). Every other line is copied byte for byte.
/// </summary>
public static class TranscriptImages
{
    /// <summary>Base64 shorter than this is left where it is (an icon is not worth a file).</summary>
    const int MinBase64 = 2048;
    public const string Marker = "reframe-image:";

    static readonly JsonSerializerOptions Write = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };

    /// <summary>The thread's images folder for <paramref name="transcript"/> (…/&lt;session&gt;.jsonl).</summary>
    public static string FolderOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "images");

    /// <summary>Rewrites <paramref name="transcript"/> with its images moved out. The thread must not run: the file is
    /// checked unchanged (length and time) before it is replaced, and the new one is checked line for line (every line
    /// JSON, as many lines, the part from the last compaction identical, every file it names there).</summary>
    public static ImagesMoved Move(string transcript, CancellationToken cancel = default)
    {
        var info = new FileInfo(transcript);
        var (length, written) = (info.Length, info.LastWriteTimeUtc);
        var boundary = LastBoundary(transcript);
        var folder = FolderOf(transcript);
        var temp = transcript + ".reframe-images";
        var files = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var images = 0;
        var changed = 0;
        var lines = 0;
        try
        {
            using (var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20))
            using (var output = new FileStream(temp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20))
            {
                long position = 0;
                foreach (var line in Lines(input))
                {
                    cancel.ThrowIfCancellationRequested();
                    lines++;
                    var before = boundary is null || position < boundary;
                    position += line.Length;
                    if (before && Worth(line) && Rewrite(line, folder, files, ref images) is { } rewritten)
                    {
                        output.Write(rewritten);
                        changed++;
                    }
                    else output.Write(line);
                }
            }
            if (changed == 0)
            {
                File.Delete(temp);
                return new ImagesMoved(0, 0, length, length, 0);
            }
            Verify(transcript, temp, lines, boundary, files);
            info.Refresh();
            if (info.Length != length || info.LastWriteTimeUtc != written)
                throw new IOException("the transcript changed while its images were moved (its thread ran?); nothing was replaced");
            File.Move(temp, transcript, overwrite: true);
            return new ImagesMoved(images, files.Count, length, new FileInfo(transcript).Length, changed);
        }
        catch
        {
            try { File.Delete(temp); } catch (IOException) { }
            throw;
        }
    }

    /// <summary>A line that may hold an image (cheap byte checks before any parsing).</summary>
    static bool Worth(byte[] line) =>
        line.Length > MinBase64 && (Contains(line, "\"base64\""u8) || Contains(line, "\"image\""u8));

    static bool Contains(byte[] line, ReadOnlySpan<byte> what) => line.AsSpan().IndexOf(what) >= 0;

    /// <summary>The line with its images moved out, or null when it has none to move.</summary>
    static byte[]? Rewrite(byte[] line, string folder, HashSet<string> files, ref int images)
    {
        JsonNode? root;
        try
        {
            root = JsonNode.Parse(line.AsSpan(0, Trimmed(line)));
        }
        catch (JsonException)
        {
            return null;
        }
        if (root is not JsonObject entry || (string?)entry["type"] != "user") return null;
        var moved = 0;
        if (entry["message"]?["content"] is JsonArray content)
            foreach (var block in content.OfType<JsonObject>().Where(b => (string?)b["type"] == "tool_result"))
                if (block["content"] is JsonArray inner)
                    for (var i = 0; i < inner.Count; i++)
                        if (inner[i] is JsonObject image && (string?)image["type"] == "image" && image["source"] is JsonObject source
                            && (string?)source["type"] == "base64" && Save((string?)source["data"], folder, files) is { } file)
                        {
                            inner[i] = new JsonObject { ["type"] = "text", ["text"] = $"[image moved out of the transcript by Reframe: {file}]" };
                            moved++;
                        }
        if (entry["toolUseResult"] is { } display) moved += MoveStrings(display, folder, files);
        if (moved == 0) return null;
        images += moved;
        var text = root.ToJsonString(Write);
        var ending = line.AsSpan().EndsWith("\r\n"u8) ? "\r\n" : line.AsSpan().EndsWith("\n"u8) ? "\n" : "";
        return Encoding.UTF8.GetBytes(text + ending);
    }

    /// <summary>Every base64 image string under <paramref name="node"/> (Claude Code's display copy: <c>base64</c> or
    /// <c>data</c> fields) is saved and replaced by <see cref="Marker"/> and its file.</summary>
    static int MoveStrings(JsonNode node, string folder, HashSet<string> files)
    {
        var moved = 0;
        switch (node)
        {
            case JsonObject obj:
                foreach (var (key, value) in obj.ToList())
                {
                    if (value is JsonValue v && key is "base64" or "data" && v.TryGetValue<string>(out var s)
                        && Save(s, folder, files) is { } file)
                    {
                        obj[key] = Marker + file;
                        moved++;
                    }
                    else if (value is not null) moved += MoveStrings(value, folder, files);
                }
                break;
            case JsonArray array:
                foreach (var item in array.ToList())
                    if (item is not null) moved += MoveStrings(item, folder, files);
                break;
        }
        return moved;
    }

    /// <summary>Writes an image once under its hash; its path, or null when <paramref name="base64"/> is no image.</summary>
    static string? Save(string? base64, string folder, HashSet<string> files)
    {
        if (base64 is null || base64.Length < MinBase64) return null;
        byte[] bytes;
        try
        {
            bytes = Convert.FromBase64String(base64);
        }
        catch (FormatException)
        {
            return null;
        }
        if (Extension(bytes) is not { } extension) return null;
        var name = Convert.ToHexString(SHA256.HashData(bytes))[..32].ToLowerInvariant() + extension;
        var path = Path.Combine(folder, name);
        if (files.Add(path) && !(File.Exists(path) && new FileInfo(path).Length == bytes.Length))
        {
            Directory.CreateDirectory(folder);
            File.WriteAllBytes(path, bytes);
        }
        return path;
    }

    /// <summary>The file extension of an image by its first bytes, or null when the bytes are no image.</summary>
    static string? Extension(byte[] b) =>
        b.Length < 12 ? null
        : b[0] == 0x89 && b[1] == (byte)'P' && b[2] == (byte)'N' && b[3] == (byte)'G' ? ".png"
        : b[0] == 0xFF && b[1] == 0xD8 ? ".jpg"
        : b[0] == (byte)'G' && b[1] == (byte)'I' && b[2] == (byte)'F' ? ".gif"
        : b[0] == (byte)'R' && b[1] == (byte)'I' && b[2] == (byte)'F' && b[3] == (byte)'F' && b[8] == (byte)'W' && b[9] == (byte)'E' && b[10] == (byte)'B' && b[11] == (byte)'P' ? ".webp"
        : null;

    /// <summary>Where the last compaction's line starts, or null without one.</summary>
    static long? LastBoundary(string transcript)
    {
        using var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20);
        long position = 0;
        long? last = null;
        foreach (var line in Lines(input))
        {
            if (Contains(line, "\"compact_boundary\""u8) && Contains(line, "\"subtype\""u8)) last = position;
            position += line.Length;
        }
        return last;
    }

    static void Verify(string original, string rewritten, int lines, long? boundary, HashSet<string> files)
    {
        foreach (var file in files)
            if (!File.Exists(file)) throw new IOException($"an image was not written: {file}");
        using var a = new FileStream(original, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20);
        using var b = new FileStream(rewritten, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
        using var left = Lines(a).GetEnumerator();
        using var right = Lines(b).GetEnumerator();
        long position = 0;
        var count = 0;
        while (left.MoveNext())
        {
            if (!right.MoveNext()) throw new IOException("the rewritten transcript is shorter");
            count++;
            var (x, y) = (left.Current, right.Current);
            var after = boundary is not null && position >= boundary;
            position += x.Length;
            if (x.AsSpan().SequenceEqual(y)) continue;
            if (after) throw new IOException($"line {count} after the last compaction changed");
            try
            {
                using var _ = JsonDocument.Parse(y.AsMemory(0, Trimmed(y)));
            }
            catch (JsonException)
            {
                throw new IOException($"line {count} of the rewritten transcript is not JSON");
            }
        }
        if (right.MoveNext() || count != lines) throw new IOException("the rewritten transcript has more lines");
    }

    /// <summary>The length of a line without its line ending.</summary>
    static int Trimmed(byte[] line)
    {
        var n = line.Length;
        while (n > 0 && line[n - 1] is 10 or 13) n--;
        return n;
    }

    /// <summary>The stream's lines as they are, each with its line ending (the last may have none).</summary>
    static IEnumerable<byte[]> Lines(Stream stream)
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
}
