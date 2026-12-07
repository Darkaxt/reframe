using System.Globalization;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>What moving a transcript's images (and its request records, <see cref="TranscriptImages.ArchivedKinds"/>) out did.</summary>
public sealed record ImagesMoved(int Images, int Files, long BytesBefore, long BytesAfter, int LinesChanged, int LinesArchived = 0, long BytesArchived = 0, int Outputs = 0, long BytesOutputs = 0, int LinesHistory = 0, long BytesHistory = 0);

/// <summary>Every move out of one transcript, added up (<see cref="TranscriptImages.LedgerFile"/>, in the images folder
/// and in the archive folder): the images or lines taken out and how much smaller the transcript became.</summary>
public sealed record MovedLedger(int Images, long BytesSaved, int Moves, DateTimeOffset LastMoved, int Lines = 0);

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
/// The same pass takes out the lines before the last compaction that Claude Code itself drops there when it compacts a
/// transcript (its own garbage collector, off by default, treats them as cleared at every compaction): the request
/// recorder's lines and progress lines (<see cref="ArchivedKinds"/>). They go, byte for byte, into a gzip file in the
/// session folder's <c>archive</c> (<see cref="ArchiveOf"/>), listed in its index.md, so nothing is lost. File-history
/// lines stay: Claude Code keeps those of messages a compaction preserved.
/// Large tool outputs there (<see cref="MinOutput"/> characters or more: a tool result's text, and any long string of
/// Claude Code's display copy of it) go to <c>outputs/&lt;hash&gt;.txt</c>, whole, once each; the transcript keeps their
/// start and a line naming the file (<see cref="OutputMoves"/>).
/// </summary>
public static class TranscriptImages
{
    /// <summary>Base64 shorter than this is left where it is (an icon is not worth a file).</summary>
    const int MinBase64 = 2048;
    /// <summary>Tool output this long (characters) or longer before the last compaction goes to a file.</summary>
    public const int MinOutput = 32 * 1024;
    public const string Marker = "reframe-image:";
    const string MovedPrefix = "[image moved out of the transcript by Reframe: ";
    public const string IndexFile = "index.md";
    /// <summary>The images folder's record of what was moved (<see cref="MovedLedger"/>), for the Disk view.</summary>
    public const string LedgerFile = "moved.json";

    static readonly JsonSerializerOptions Write = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };
    /// <summary>One move at a time (the background sweep and the Disk view's button).</summary>
    static readonly object Gate = new();

    /// <summary>Line types moved to the archive from before the last compaction: those Claude Code 2.1.322's transcript
    /// compaction classes "boundary-cleared" (except file-history and last-prompt, small and kept as they are).</summary>
    public static readonly IReadOnlySet<string> ArchivedKinds = new HashSet<string>(StringComparer.Ordinal) { "api-request", "api-request-blob", "api-request-shape", "progress" };

    /// <summary>The thread's images folder for <paramref name="transcript"/> (…/&lt;session&gt;.jsonl).</summary>
    public static string FolderOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "images");

    /// <summary>The thread's folder of tool outputs moved out of <paramref name="transcript"/>.</summary>
    public static string OutputsOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "outputs");

    /// <summary>The thread's archive folder for <paramref name="transcript"/>: gzip files of the lines moved out.</summary>
    public static string ArchiveOf(string transcript) =>
        Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "archive");

    /// <summary>The file a moved image's text block names, or null when <paramref name="text"/> is not one.</summary>
    public static string? MovedFile(string? text) =>
        text is not null && text.StartsWith(MovedPrefix, StringComparison.Ordinal) && text.EndsWith(']') ? text[MovedPrefix.Length..^1] : null;

    /// <summary>Rewrites <paramref name="transcript"/> with its images before the last compaction moved out, and the lines
    /// there that Claude Code no longer reads moved to the thread's history (<see cref="TranscriptHistory"/>). The new
    /// file is checked line for line against the old (every line in it, the archive or the history, in order; every changed
    /// line JSON; the part from the last compaction identical; every image file written). Its thread may be running: what
    /// it appends meanwhile is taken in after checking the file was only appended to; a file rewritten meanwhile, or
    /// written to at the very moment of the replacement, is left as it is.</summary>
    public static ImagesMoved Move(string transcript, CancellationToken cancel = default)
    {
        lock (Gate) return MoveNow(transcript, cancel);
    }

    static ImagesMoved MoveNow(string transcript, CancellationToken cancel)
    {
        var info = new FileInfo(transcript);
        var length = info.Length;
        if (LastBoundary(transcript) is not { } boundary) return new ImagesMoved(0, 0, length, length, 0);
        var folder = FolderOf(transcript);
        var archiveFolder = ArchiveOf(transcript);
        var temp = transcript + ".reframe-images";
        var archiveTemp = transcript + ".reframe-archive";
        var historyTemp = transcript + ".reframe-history";
        // Which lines before the last compaction Claude Code no longer reads: they go to the history.
        var plan = TranscriptKeep.Plan(transcript, boundary);
        var historyStart = plan is null ? 0 : TranscriptHistory.LineCount(transcript);
        var turns = new List<TranscriptHistory.Turn>();
        var scratch = new TranscriptModel();
        var historyLines = 0;
        long historyBytes = 0;
        // The end of what was read, to tell an append (a running thread's) from a rewrite.
        var tail = new MemoryStream();
        var files = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        var index = new StringBuilder();
        var kinds = new SortedDictionary<string, int>(StringComparer.Ordinal);
        var outputs = new OutputMoves(OutputsOf(transcript));
        var images = 0;
        var changed = 0;
        var lines = 0;
        var archived = 0;
        long archivedBytes = 0;
        try
        {
            using (var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20))
            using (var output = new FileStream(temp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20))
            using (var archive = new GZipStream(new FileStream(archiveTemp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20), CompressionLevel.Optimal))
            using (var history = new FileStream(historyTemp, FileMode.Create, FileAccess.Write, FileShare.None, 1 << 20))
            {
                long position = 0;
                foreach (var line in Lines(input))
                {
                    cancel.ThrowIfCancellationRequested();
                    // What a running thread appends meanwhile is taken after the check below, not here.
                    if (position + line.Length > length || line[^1] != (byte)'\n')
                    {
                        length = position;
                        break;
                    }
                    lines++;
                    var before = position < boundary;
                    position += line.Length;
                    tail.SetLength(0);
                    tail.Write(line, Math.Max(0, line.Length - TailCheck), Math.Min(line.Length, TailCheck));
                    if (before && Archivable(line) is { } kind)
                    {
                        archive.Write(line);
                        archived++;
                        archivedBytes += line.Length;
                        kinds[kind] = kinds.GetValueOrDefault(kind) + 1;
                    }
                    else if (before && plan is not null && plan[lines - 1])
                    {
                        // To the history, with its images moved out too (its outputs stay: the history is compressed).
                        history.Write(Worth(line) && Rewrite(line, folder, files, index, null, ref images) is { } lighter ? lighter : line);
                        historyLines++;
                        historyBytes += line.Length;
                        if (Contains(line, "\"type\":\"user\""u8) && Turn(line, historyStart + historyLines, scratch) is { } turn) turns.Add(turn);
                    }
                    else if (before && Worth(line) && Rewrite(line, folder, files, index, outputs, ref images) is { } rewritten)
                    {
                        output.Write(rewritten);
                        changed++;
                    }
                    else output.Write(line);
                }
                // A running thread's appends since the read: copied as they are (they come after the compaction).
                CatchUp(transcript, output, ref length, tail.ToArray(), ref lines);
            }
            if (changed == 0 && archived == 0 && historyLines == 0)
            {
                File.Delete(temp);
                File.Delete(archiveTemp);
                File.Delete(historyTemp);
                return new ImagesMoved(0, 0, length, length, 0);
            }
            Verify(transcript, temp, archived > 0 ? archiveTemp : null, historyLines > 0 ? historyTemp : null, plan, lines, length, boundary, files.Concat(outputs.Files));
            // Appended to since: taken in too, checked against what was read.
            using (var output = new FileStream(temp, FileMode.Append, FileAccess.Write, FileShare.None, 1 << 20))
                CatchUp(transcript, output, ref length, tail.ToArray(), ref lines);
            var now = DateTimeOffset.UtcNow;
            string? archiveFile = null;
            if (archived > 0)
            {
                Directory.CreateDirectory(archiveFolder);
                archiveFile = Path.Combine(archiveFolder, now.ToString("yyyyMMdd-HHmmssfff", CultureInfo.InvariantCulture) + ".jsonl.gz");
                File.Move(archiveTemp, archiveFile);
            }
            else File.Delete(archiveTemp);
            long? historyWas = null;
            try
            {
                if (historyLines > 0) historyWas = TranscriptHistory.Append(transcript, historyTemp);
                // The last look: nothing may have come in since the catch-up (a line written now would be lost).
                info.Refresh();
                if (info.Length != length) throw new IOException("the transcript was written to while it was replaced; nothing was replaced");
                File.Move(temp, transcript, overwrite: true);
            }
            catch
            {
                // The transcript keeps its lines, so the archive and the history of them go.
                if (archiveFile is not null) File.Delete(archiveFile);
                if (historyWas is { } was) TranscriptHistory.Undo(transcript, was);
                throw;
            }
            File.Delete(historyTemp);
            // Claude Code's resume shortcut (off on Windows) points into the old file: it is dropped, as its own GC does.
            File.Delete(Path.Combine(Path.GetDirectoryName(transcript)!, Path.GetFileNameWithoutExtension(transcript), "resume-head.jsonl"));
            var after = new FileInfo(transcript).Length;
            // What the rewritten lines lost, split between images and outputs: the outputs' share is counted in
            // characters' bytes (the line's own escaping may differ a little); when only one of them moved, it is exact.
            var rest = length - after - archivedBytes - historyBytes;
            var outputsSaved = outputs.Count == 0 ? 0 : images == 0 ? rest : Math.Min(outputs.Saved, rest);
            if (images > 0)
            {
                AppendIndex(folder, index.ToString());
                Record(folder, images, rest - outputsSaved, now);
            }
            if (outputs.Count > 0) Record(outputs.Folder, 0, outputsSaved, now, outputs.Count);
            if (archiveFile is not null)
            {
                AppendArchiveIndex(archiveFolder, archiveFile, archived, archivedBytes, kinds, now);
                Record(archiveFolder, 0, archivedBytes, now, archived);
            }
            if (historyLines > 0)
            {
                TranscriptHistory.AppendIndex(transcript, turns, historyStart + 1, historyLines, now);
                Record(TranscriptHistory.FolderOf(transcript), 0, historyBytes, now, historyLines);
            }
            return new ImagesMoved(images, files.Count, length, after, changed, archived, archivedBytes, outputs.Count, outputsSaved, historyLines, historyBytes);
        }
        catch
        {
            try { File.Delete(temp); } catch (IOException) { }
            try { File.Delete(archiveTemp); } catch (IOException) { }
            try { File.Delete(historyTemp); } catch (IOException) { }
            throw;
        }
    }

    /// <summary>How much of the end of what was read is checked again before a running thread's appends are taken in.</summary>
    const int TailCheck = 64 * 1024;

    /// <summary>Takes in the whole lines appended to <paramref name="transcript"/> since <paramref name="length"/> (a
    /// running thread's), after checking the file still ends, at that length, as it did when it was read (only appended
    /// to, not rewritten); throws when it was rewritten or got shorter.</summary>
    static void CatchUp(string transcript, Stream output, ref long length, byte[] tail, ref int lines)
    {
        using var input = new FileStream(transcript, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20);
        if (input.Length < length) throw new IOException("the transcript got shorter while it was moved; nothing was replaced");
        var check = new byte[tail.Length];
        input.Seek(length - tail.Length, SeekOrigin.Begin);
        input.ReadExactly(check);
        if (!check.AsSpan().SequenceEqual(tail)) throw new IOException("the transcript was rewritten while it was moved; nothing was replaced");
        if (input.Length == length) return;
        foreach (var line in Lines(input))
        {
            if (line[^1] != (byte)'\n') break;
            output.Write(line);
            length += line.Length;
            lines++;
        }
    }

    /// <summary>A moved user line as a turn of the history's index, or null when it is not a message (a tool result).</summary>
    static TranscriptHistory.Turn? Turn(byte[] line, int at, TranscriptModel scratch)
    {
        scratch.Reset();
        scratch.Append([Encoding.UTF8.GetString(line.AsSpan(0, Trimmed(line)))]);
        if (scratch.Items.OfType<UserMessageItem>().FirstOrDefault() is not { } user || user.Text.StartsWith("[Image: source:", StringComparison.Ordinal)) return null;
        DateTimeOffset? when = DateTimeOffset.TryParse(user.Timestamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var parsed) ? parsed : null;
        return new TranscriptHistory.Turn(at, when, TranscriptIndex.IsMine(user.Text), TranscriptIndex.Snippet(user.Text));
    }

    /// <summary>The line's type when it goes to the archive (<see cref="ArchivedKinds"/>), else null; cheap byte checks first.</summary>
    static string? Archivable(byte[] line)
    {
        if (!Contains(line, "\"api-request"u8) && !Contains(line, "\"progress\""u8)) return null;
        return TopType(line) is { } kind && ArchivedKinds.Contains(kind) ? kind : null;
    }

    /// <summary>The top-level <c>type</c> of a JSON line, or null.</summary>
    static string? TopType(byte[] line)
    {
        try
        {
            var reader = new Utf8JsonReader(line.AsSpan(0, Trimmed(line)));
            if (!reader.Read() || reader.TokenType != JsonTokenType.StartObject) return null;
            while (reader.Read() && reader.TokenType == JsonTokenType.PropertyName)
            {
                var isType = reader.ValueTextEquals("type"u8);
                reader.Read();
                if (isType) return reader.TokenType == JsonTokenType.String ? reader.GetString() : null;
                reader.Skip();
            }
        }
        catch (JsonException)
        {
        }
        return null;
    }

    static void AppendArchiveIndex(string folder, string file, int lines, long bytes, SortedDictionary<string, int> kinds, DateTimeOffset at)
    {
        var path = Path.Combine(folder, IndexFile);
        var entry = $"- {at.ToLocalTime():yyyy-MM-dd HH:mm} · {Path.GetFileName(file)} · {lines:N0} lines, {bytes:N0} bytes · "
            + string.Join(", ", kinds.Select(k => $"{k.Key} {k.Value:N0}")) + "\n";
        if (!File.Exists(path))
            entry = "# Lines moved out of this thread's transcript\n\n"
                + "Lines from before a compaction that Claude Code drops there anyway: its API request records (api-request, "
                + "api-request-blob, api-request-shape) and progress lines. Each file is gzip, holding the lines byte for byte "
                + "as they were in the transcript, in order. One line per move: when, the file, how many lines, of which types.\n\n" + entry;
        File.AppendAllText(path, entry);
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
    public static void Record(string folder, int images, long bytesSaved, DateTimeOffset at, int lines = 0)
    {
        var was = Ledger(folder);
        var now = new MovedLedger((was?.Images ?? 0) + images, (was?.BytesSaved ?? 0) + bytesSaved, (was?.Moves ?? 0) + 1, at, (was?.Lines ?? 0) + lines);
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

    /// <summary>A line that may hold an image or a large tool output (cheap byte checks before any parsing).</summary>
    static bool Worth(byte[] line) =>
        line.Length > MinBase64 && (Contains(line, "\"base64\""u8) || Contains(line, "\"image\""u8))
        || line.Length > MinOutput && Contains(line, "\"tool_result\""u8);

    static bool Contains(byte[] line, ReadOnlySpan<byte> what) => line.AsSpan().IndexOf(what) >= 0;

    /// <summary>The line with its images and large tool outputs moved out, or null when it has none to move.</summary>
    static byte[]? Rewrite(byte[] line, string folder, HashSet<string> files, StringBuilder index, OutputMoves? outputs, ref int images)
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
        var outputsBefore = outputs?.Count ?? 0;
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
                else if ((string?)block["type"] == "tool_result")
                {
                    if (block["content"] is JsonArray inner)
                        for (var j = 0; j < inner.Count; j++)
                            if (inner[j] is JsonObject image && (string?)image["type"] == "image" && MoveBlock(image, folder, files) is { } file)
                            {
                                inner[j] = Moved(file);
                                index.Append($"- {when} · tool result · {Path.GetFileName(file)}\n");
                                moved++;
                            }
                    outputs?.Result(block);
                }
            }
        }
        if (entry["toolUseResult"] is { } display)
        {
            moved += MoveStrings(display, folder, files);
            outputs?.Strings(display);
        }
        if (moved == 0 && (outputs?.Count ?? 0) == outputsBefore) return null;
        images += moved;
        var text = root.ToJsonString(Write);
        var ending = line.AsSpan().EndsWith("\r\n"u8) ? "\r\n" : line.AsSpan().EndsWith("\n"u8) ? "\n" : "";
        return Encoding.UTF8.GetBytes(text + ending);
    }

    /// <summary>Large tool outputs moved to files, once each by their content's hash; how many and the bytes saved.</summary>
    sealed class OutputMoves(string folder)
    {
        const int Head = 4000;
        public const string Prefix = "[output moved out of the transcript by Reframe: ";
        public string Folder => folder;
        public HashSet<string> Files { get; } = new(StringComparer.OrdinalIgnoreCase);
        public int Count { get; private set; }
        public long Saved { get; private set; }

        /// <summary>A tool_result block's text: its content as one string, or its text blocks.</summary>
        public void Result(JsonObject block)
        {
            if (block["content"] is JsonValue value && value.TryGetValue<string>(out var text))
            {
                if (Replace(text) is { } replaced) block["content"] = replaced;
            }
            else if (block["content"] is JsonArray parts)
                foreach (var part in parts.OfType<JsonObject>())
                    if ((string?)part["type"] == "text" && part["text"] is JsonValue t && t.TryGetValue<string>(out var s) && Replace(s) is { } r)
                        part["text"] = r;
        }

        /// <summary>Every long string under <paramref name="node"/> (the display copy: stdout, a file's content ...).</summary>
        public void Strings(JsonNode node)
        {
            switch (node)
            {
                case JsonObject obj:
                    foreach (var (key, value) in obj.ToList())
                    {
                        if (value is JsonValue v && v.TryGetValue<string>(out var s))
                        {
                            if (Replace(s) is { } r) obj[key] = r;
                        }
                        else if (value is not null) Strings(value);
                    }
                    break;
                case JsonArray array:
                    for (var i = 0; i < array.Count; i++)
                    {
                        if (array[i] is JsonValue v && v.TryGetValue<string>(out var s))
                        {
                            if (Replace(s) is { } r) array[i] = r;
                        }
                        else if (array[i] is { } item) Strings(item);
                    }
                    break;
            }
        }

        string? Replace(string text)
        {
            if (text.Length < MinOutput) return null;
            var bytes = Encoding.UTF8.GetBytes(text);
            var path = Path.Combine(folder, Convert.ToHexString(SHA256.HashData(bytes))[..32].ToLowerInvariant() + ".txt");
            if (Files.Add(path) && !(File.Exists(path) && new FileInfo(path).Length == bytes.Length))
            {
                Directory.CreateDirectory(folder);
                File.WriteAllBytes(path, bytes);
            }
            var cut = char.IsHighSurrogate(text[Head - 1]) ? Head - 1 : Head;
            var replaced = text[..cut] + $"\n… {Prefix}{path}, {text.Length:N0} characters in all]";
            Count++;
            Saved += bytes.Length - Encoding.UTF8.GetByteCount(replaced);
            return replaced;
        }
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

    /// <summary>Every line of <paramref name="original"/> is in <paramref name="rewritten"/> (the same, or, before the last
    /// compaction, rewritten as JSON), or, when it is an archived kind before the last compaction, the same in the gzip
    /// <paramref name="archive"/>, in order.</summary>
    static void Verify(string original, string rewritten, string? archive, string? history, System.Collections.BitArray? plan, int lines, long length, long boundary, IEnumerable<string> files)
    {
        foreach (var file in files)
            if (!File.Exists(file)) throw new IOException($"an image was not written: {file}");
        using var a = new FileStream(original, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 1 << 20);
        using var b = new FileStream(rewritten, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
        using var c = archive is null ? null : new GZipStream(new FileStream(archive, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20), CompressionMode.Decompress);
        using var left = Lines(a).GetEnumerator();
        using var right = Lines(b).GetEnumerator();
        using var kept = c is null ? null : Lines(c).GetEnumerator();
        using var d = history is null ? null : new FileStream(history, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
        using var moved = d is null ? null : Lines(d).GetEnumerator();
        long position = 0;
        var count = 0;
        while (position < length && left.MoveNext())
        {
            count++;
            var x = left.Current;
            var after = position >= boundary;
            position += x.Length;
            if (!after && Archivable(x) is not null)
            {
                if (kept is null || !kept.MoveNext() || !x.AsSpan().SequenceEqual(kept.Current))
                    throw new IOException($"line {count} is not in the archive as it was");
                continue;
            }
            var toHistory = !after && plan is not null && plan[count - 1];
            if (toHistory && (moved is null || !moved.MoveNext())) throw new IOException($"line {count} is not in the history");
            if (!toHistory && !right.MoveNext()) throw new IOException("the rewritten transcript is shorter");
            var y = toHistory ? moved!.Current : right.Current;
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
        if (kept is not null && kept.MoveNext()) throw new IOException("the archive has more lines");
        if (moved is not null && moved.MoveNext()) throw new IOException("the history has more lines");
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
