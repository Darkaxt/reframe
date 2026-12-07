using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>What moving a transcript's images out did.</summary>
public sealed record ImagesMoved(int Images, int Files, long BytesBefore, long BytesAfter, int LinesChanged);

/// <summary>Every move of one transcript's images, added up (<see cref="TranscriptImages.LedgerFile"/>): the images
/// taken out and how much smaller the transcript became.</summary>
public sealed record MovedLedger(int Images, long BytesSaved, int Moves, DateTimeOffset LastMoved);

/// <summary>
/// Moves the images of a Claude Code transcript that sit before its last compaction out of it, into the thread's own
/// session folder (<c>projects/&lt;project&gt;/&lt;session&gt;/images</c>, beside its subagents and tool results, so
/// archiving or deleting the thread takes them too). A resume never sends that part to the model: there the images only
/// take room (a long thread's transcript reaches gigabytes), and the thread cannot see them anyway. Each image is
/// written once, named by its content's hash: the copy the model got and Claude Code's display copy of it
/// (<c>toolUseResult</c>), and repeats, share one file. An image block becomes a text block naming the file
/// (<see cref="MovedFile"/>; the chat view shows the picture from it), a display copy's base64 becomes
/// <c>reframe-image:&lt;file&gt;</c>. <c>images/index.md</c> lists each image with when it came and what was said with it,
/// so a thread can find what was shared before its compaction. Without a compaction nothing is moved. Every other line
/// is copied byte for byte.
/// </summary>
public static class TranscriptImages
{
    /// <summary>Base64 shorter than this is left where it is (an icon is not worth a file).</summary>
    const int MinBase64 = 2048;
    public const string Marker = "reframe-image:";
    const string MovedPrefix = "[image moved out of the transcript by Reframe: ";
    public const string IndexFile = "index.md";
    /// <summary>The images folder's record of what was moved (<see cref="MovedLedger"/>), for the Disk view.</summary>
    public const string LedgerFile = "moved.json";

    static readonly JsonSerializerOptions Write = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };
    /// <summary>One move at a time (the background sweep and the Disk view's button).</summary>
    static readonly object Gate = new();

    /// <summary>The thread's images folder for <paramref name="transcript"/> (…/&lt;session&gt;.jsonl).</summary>
    public static string FolderOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "images");

    /// <summary>The file a moved image's text block names, or null when <paramref name="text"/> is not one.</summary>
    public static string? MovedFile(string? text) =>
        text is not null && text.StartsWith(MovedPrefix, StringComparison.Ordinal) && text.EndsWith(']') ? text[MovedPrefix.Length..^1] : null;

    /// <summary>Rewrites <paramref name="transcript"/> with its images before the last compaction moved out. The thread
    /// must not run: the file is checked unchanged (length and time) before it is replaced, and the new one is checked
    /// line for line (as many lines, every changed line JSON, the part from the last compaction identical, every image
    /// file written).</summary>
    public static ImagesMoved Move(string transcript, CancellationToken cancel = default)
    {
        lock (Gate) return MoveNow(transcript, cancel);
    }

    static ImagesMoved MoveNow(string transcript, CancellationToken cancel)
    {
        var info = new FileInfo(transcript);
        var (length, written) = (info.Length, info.LastWriteTimeUtc);
        if (LastBoundary(transcript) is not { } boundary) return new ImagesMoved(0, 0, length, length, 0);
        var folder = FolderOf(transcript);
        var temp = transcript + ".reframe-images";
        var files = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var index = new StringBuilder();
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
                    var before = position < boundary;
                    position += line.Length;
                    if (before && Worth(line) && Rewrite(line, folder, files, index, ref images) is { } rewritten)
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
            AppendIndex(folder, index.ToString());
            var after = new FileInfo(transcript).Length;
            Record(folder, images, length - after, DateTimeOffset.UtcNow);
            return new ImagesMoved(images, files.Count, length, after, changed);
        }
        catch
        {
            try { File.Delete(temp); } catch (IOException) { }
            throw;
        }
    }

    /// <summary>What was moved out of the transcript whose images folder is <paramref name="folder"/>, or null when
    /// nothing was recorded (no move yet, or moves before the record was kept and not found in the log).</summary>
    public static MovedLedger? Ledger(string folder)
    {
        try
        {
            var file = Path.Combine(folder, LedgerFile);
            return File.Exists(file) ? JsonSerializer.Deserialize<MovedLedger>(File.ReadAllText(file), LedgerJson) : null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return null;
        }
    }

    static readonly JsonSerializerOptions LedgerJson = new(JsonSerializerDefaults.Web);

    /// <summary>Adds a move to the folder's ledger (<see cref="LedgerFile"/>).</summary>
    public static void Record(string folder, int images, long bytesSaved, DateTimeOffset at)
    {
        var was = Ledger(folder);
        var now = new MovedLedger((was?.Images ?? 0) + images, (was?.BytesSaved ?? 0) + bytesSaved, (was?.Moves ?? 0) + 1, at);
        try
        {
            Directory.CreateDirectory(folder);
            File.WriteAllText(Path.Combine(folder, LedgerFile), JsonSerializer.Serialize(now, LedgerJson));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // The ledger only feeds the Disk view's numbers; the move itself is done.
        }
    }

    static void AppendIndex(string folder, string entries)
    {
        var file = Path.Combine(folder, IndexFile);
        if (!File.Exists(file))
            entries = "# Images moved out of this thread's transcript\n\n"
                + "Images from before a compaction, which the thread no longer sees. One line per image as it came: when, who "
                + "shared it (the user, or a tool result), the file in this folder, and what was said with it.\n\n" + entries;
        File.AppendAllText(file, entries);
    }

    /// <summary>A line that may hold an image (cheap byte checks before any parsing).</summary>
    static bool Worth(byte[] line) =>
        line.Length > MinBase64 && (Contains(line, "\"base64\""u8) || Contains(line, "\"image\""u8));

    static bool Contains(byte[] line, ReadOnlySpan<byte> what) => line.AsSpan().IndexOf(what) >= 0;

    /// <summary>The line with its images moved out, or null when it has none to move.</summary>
    static byte[]? Rewrite(byte[] line, string folder, HashSet<string> files, StringBuilder index, ref int images)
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
        var when = Time((string?)entry["timestamp"]);
        if (entry["message"]?["content"] is JsonArray content)
        {
            var said = string.Join(" ", content.OfType<JsonObject>().Where(b => (string?)b["type"] == "text").Select(b => (string?)b["text"])).Trim();
            for (var i = 0; i < content.Count; i++)
            {
                if (content[i] is not JsonObject block) continue;
                if ((string?)block["type"] == "image" && MoveBlock(block, folder, files) is { } pasted)
                {
                    content[i] = Moved(pasted);
                    index.Append($"- {when} · shared by the user · {Path.GetFileName(pasted)}{(said.Length > 0 ? " · with: " + Quote(said) : "")}\n");
                    moved++;
                }
                else if ((string?)block["type"] == "tool_result" && block["content"] is JsonArray inner)
                    for (var j = 0; j < inner.Count; j++)
                        if (inner[j] is JsonObject image && (string?)image["type"] == "image" && MoveBlock(image, folder, files) is { } file)
                        {
                            inner[j] = Moved(file);
                            index.Append($"- {when} · tool result · {Path.GetFileName(file)}\n");
                            moved++;
                        }
            }
        }
        if (entry["toolUseResult"] is { } display) moved += MoveStrings(display, folder, files);
        if (moved == 0) return null;
        images += moved;
        var text = root.ToJsonString(Write);
        var ending = line.AsSpan().EndsWith("\r\n"u8) ? "\r\n" : line.AsSpan().EndsWith("\n"u8) ? "\n" : "";
        return Encoding.UTF8.GetBytes(text + ending);
    }

    static JsonObject Moved(string file) => new() { ["type"] = "text", ["text"] = MovedPrefix + file + "]" };

    static string? MoveBlock(JsonObject image, string folder, HashSet<string> files) =>
        image["source"] is JsonObject source && (string?)source["type"] == "base64" ? Save((string?)source["data"], folder, files) : null;

    static string Time(string? timestamp) =>
        DateTimeOffset.TryParse(timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var t)
            ? t.ToLocalTime().ToString("yyyy-MM-dd HH:mm", CultureInfo.InvariantCulture) : "unknown time";

    static string Quote(string said)
    {
        var line = string.Join(" ", said.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries)).Trim();
        return "\"" + (line.Length > 200 ? line[..200] + "…" : line) + "\"";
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
                    if (value is JsonValue v && key is "base64" or "data" && v.TryGetValue<string>(out var s) && Save(s, folder, files) is { } file)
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

    static void Verify(string original, string rewritten, int lines, long boundary, HashSet<string> files)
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
            var after = position >= boundary;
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
