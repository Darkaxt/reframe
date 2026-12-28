using System.Text.Json;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class TranscriptImagesTests
{
    static byte[] Png(byte fill)
    {
        var bytes = new byte[4000];
        Array.Fill(bytes, fill);
        byte[] header = [0x89, (byte)'P', (byte)'N', (byte)'G', 0x0D, 0x0A, 0x1A, 0x0A];
        header.CopyTo(bytes, 0);
        return bytes;
    }

    static string ToolResult(string data, string uuid) =>
        """{"type":"user","uuid":"UUID","timestamp":"2026-12-01T10:00:00Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"DATA"}}]}]},"toolUseResult":{"type":"image","file":{"base64":"DATA","type":"image/png","originalSize":4000}}}"""
            .Replace("UUID", uuid).Replace("DATA", data);

    static string Pasted(string data) =>
        """{"type":"user","uuid":"u2","timestamp":"2026-12-01T10:05:00Z","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"DATA"}},{"type":"text","text":"look at this layout"}]}}"""
            .Replace("DATA", data);

    /// <summary>A line Reframe must copy byte for byte, with characters a reserializer would escape.</summary>
    const string Other = "{\"type\":\"assistant\",\"uuid\":\"x\",\"message\":{\"content\":\"cafe <tag> & 'quote'\"}}";
    const string Compact = """{"type":"system","subtype":"compact_boundary","uuid":"u3"}""";

    /// <summary>A compaction that preserved <paramref name="uuids"/>: those messages stay in the transcript.</summary>
    static string Kept(params string[] uuids) =>
        """{"type":"system","subtype":"compact_boundary","uuid":"u3","compactMetadata":{"preservedMessages":{"uuids":IDS}}}"""
            .Replace("IDS", JsonSerializer.Serialize(uuids));

    static string TempDir()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-images-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(Path.Combine(dir, "projects", "p"));
        return dir;
    }

    [Fact]
    public void MovesTheImagesBeforeTheLastCompactionOnceEach()
    {
        var dir = TempDir();
        try
        {
            var png = Png(7);
            var data = Convert.ToBase64String(png);
            string[] lines = [ToolResult(data, "u1"), Pasted(data), Other, Kept("u1", "u2", "x"), ToolResult(Convert.ToBase64String(Png(9)), "u4")];
            var file = Path.Combine(dir, "projects", "p", "s1.jsonl");
            File.WriteAllText(file, string.Join("\n", lines) + "\n");

            var moved = TranscriptImages.Move(file);

            Assert.Equal(3, moved.Images);
            Assert.Equal(1, moved.Files);
            Assert.Equal(2, moved.LinesChanged);
            Assert.True(moved.BytesBefore - moved.BytesAfter > 3 * data.Length - 2000);
            var now = File.ReadAllText(file).Split('\n');
            Assert.Equal(6, now.Length);
            Assert.Equal(lines[2..], now[2..5]);
            Assert.DoesNotContain(data, now[0] + now[1]);

            var folder = TranscriptImages.FolderOf(file);
            var saved = Assert.Single(Directory.GetFiles(folder, "*.png"));
            Assert.Equal(png, File.ReadAllBytes(saved));
            using (var doc = JsonDocument.Parse(now[0]))
            {
                var root = doc.RootElement;
                Assert.Equal("u1", root.GetProperty("uuid").GetString());
                var block = root.GetProperty("message").GetProperty("content")[0].GetProperty("content")[0];
                Assert.Equal("text", block.GetProperty("type").GetString());
                Assert.Equal(saved, TranscriptImages.MovedFile(block.GetProperty("text").GetString()));
                Assert.Equal(TranscriptImages.Marker + saved, root.GetProperty("toolUseResult").GetProperty("file").GetProperty("base64").GetString());
            }

            // The chat view still shows the pasted picture, now from its file.
            var model = new TranscriptModel();
            model.Append([now[1]]);
            var user = Assert.Single(model.Items.OfType<UserMessageItem>());
            Assert.Equal([new ChatPicture(File: saved)], user.Images);
            Assert.Contains("look at this layout", user.Text);

            var index = File.ReadAllText(Path.Combine(folder, TranscriptImages.IndexFile));
            Assert.Contains("tool result · " + Path.GetFileName(saved), index);
            Assert.Contains("shared by the user · " + Path.GetFileName(saved) + " · with: \"look at this layout\"", index);

            var ledger = TranscriptImages.Ledger(folder);
            Assert.NotNull(ledger);
            Assert.Equal((3, moved.BytesBefore - moved.BytesAfter, 1), (ledger.Images, ledger.BytesSaved, ledger.Moves));

            Assert.Equal(0, TranscriptImages.Move(file).Images);
            Assert.False(File.Exists(file + ".reframe-images"));
            Assert.Equal(1, TranscriptImages.Ledger(folder)!.Moves);
            var groups = ThreadFiles.Measure(dir, "s1");
            Assert.Equal(["Transcript", "Moved images"], groups.Select(g => g.Name));
            // The ledger is in the images folder; the Disk view tells how much smaller the transcript became.
            Assert.Equal(moved.BytesBefore - moved.BytesAfter, groups[1].Moved!.BytesSaved);
            Assert.Equal(3, groups[1].Files); // the image, index.md and moved.json
            var disk = new DiskThread(new DiskThreadInfo("t", "s1", "T", "ended", "claude"), groups, []);
            Assert.Equal(moved.BytesBefore - moved.BytesAfter, disk.SavedBytes);

            TranscriptImages.Record(folder, 2, 100, DateTimeOffset.UtcNow);
            Assert.Equal((5, moved.BytesBefore - moved.BytesAfter + 100, 2), (TranscriptImages.Ledger(folder)!.Images, TranscriptImages.Ledger(folder)!.BytesSaved, TranscriptImages.Ledger(folder)!.Moves));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void ArchivesTheRequestRecordsBeforeTheLastCompaction()
    {
        var dir = TempDir();
        try
        {
            const string Request = """{"type":"api-request","uuid":"r1","params":{"model":"m"},"cache":"x"}""";
            const string Blob = """{"sessionId":"s","type":"api-request-blob","hash":"h1","text":"system prompt é <b>"}""";
            const string Shape = """{"type":"api-request-shape","shape":{"tools":[1,2,3]}}""";
            const string Progress = """{"type":"progress","data":{"type":"agent_progress"}}""";
            // A user line that only mentions those words stays.
            const string Mention = """{"type":"user","uuid":"u9","message":{"content":"the \"progress\" and \"api-request\" lines"}}""";
            var png = Convert.ToBase64String(Png(5));
            string[] lines = [Request, ToolResult(png, "u1"), Blob, Other, Shape, Progress, Mention, Kept("u1", "x", "u9"), Request, Progress, Other];
            var file = Path.Combine(dir, "projects", "p", "s3.jsonl");
            File.WriteAllText(file, string.Join("\n", lines) + "\n");

            var moved = TranscriptImages.Move(file);

            Assert.Equal((2, 4), (moved.Images, moved.LinesArchived)); // the image and its display copy
            long archived = new[] { Request, Blob, Shape, Progress }.Sum(l => System.Text.Encoding.UTF8.GetByteCount(l) + 1);
            Assert.Equal(archived, moved.BytesArchived);
            var now = File.ReadAllText(file).Split('\n');
            Assert.Equal(8, now.Length);
            Assert.Equal(new[] { Other, Mention, lines[7], Request, Progress, Other, "" }, now[1..]);

            var archive = TranscriptImages.ArchiveOf(file);
            var gz = Assert.Single(Directory.GetFiles(archive, "*.jsonl.gz"));
            using (var reader = new StreamReader(new System.IO.Compression.GZipStream(File.OpenRead(gz), System.IO.Compression.CompressionMode.Decompress)))
                Assert.Equal(string.Join("\n", Request, Blob, Shape, Progress) + "\n", reader.ReadToEnd());
            var index = File.ReadAllText(Path.Combine(archive, TranscriptImages.IndexFile));
            Assert.Contains(Path.GetFileName(gz) + " · 4 lines", index);
            Assert.Contains("api-request 1, api-request-blob 1, api-request-shape 1, progress 1", index);

            // Each folder's ledger has its own share of what the transcript lost.
            var lines2 = TranscriptImages.Ledger(archive)!;
            var images = TranscriptImages.Ledger(TranscriptImages.FolderOf(file))!;
            Assert.Equal((4, archived, 0), (lines2.Lines, lines2.BytesSaved, lines2.Images));
            Assert.Equal(moved.BytesBefore - moved.BytesAfter, images.BytesSaved + lines2.BytesSaved);

            var groups = ThreadFiles.Measure(dir, "s3");
            Assert.Equal(["Transcript", ThreadFiles.MovedImages, ThreadFiles.ArchivedLines], groups.Select(g => g.Name));
            var report = new DiskReport([new DiskThread(new DiskThreadInfo("t", "s3", "T", "ended", "claude"), groups, [])], LedgerReport.Empty, DateTimeOffset.Now);
            Assert.Equal(moved.BytesBefore - moved.BytesAfter, report.SavedBytes);
            Assert.Equal(groups[1].Bytes + groups[2].Bytes, report.MovedBytes);

            // A second pass finds nothing left to move.
            var again = TranscriptImages.Move(file);
            Assert.Equal((0, 0), (again.Images, again.LinesArchived));
            Assert.Single(Directory.GetFiles(archive, "*.jsonl.gz"));
            Assert.False(File.Exists(file + ".reframe-archive"));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void MovesLargeToolOutputsBeforeTheLastCompactionToFiles()
    {
        var dir = TempDir();
        try
        {
            var big = string.Concat(Enumerable.Range(0, 4000).Select(i => $"line {i} \"q\" é\n"));
            var json = JsonSerializer.Serialize(big);
            var bash = """{"type":"user","uuid":"b1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":OUT}]},"toolUseResult":{"stdout":OUT,"stderr":"","interrupted":false}}"""
                .Replace("OUT", json);
            var read = """{"type":"user","uuid":"b2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text":OUT}]}]}}"""
                .Replace("OUT", json);
            const string Small = """{"type":"user","uuid":"b3","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t3","content":"short"}]},"toolUseResult":{"stdout":"short"}}""";
            const string Call = """{"type":"assistant","uuid":"a1","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"seq"}}]}}""";
            string[] lines = [Call, bash, read, Small, Kept("a1", "b1", "b2", "b3"), bash];
            var file = Path.Combine(dir, "projects", "p", "s4.jsonl");
            File.WriteAllText(file, string.Join("\n", lines) + "\n");

            var moved = TranscriptImages.Move(file);

            Assert.Equal((0, 0, 3), (moved.Images, moved.LinesArchived, moved.Outputs));
            var outputs = TranscriptImages.OutputsOf(file);
            var saved = Assert.Single(Directory.GetFiles(outputs, "*.txt"));
            Assert.Equal(big, File.ReadAllText(saved));
            var now = File.ReadAllText(file).Split('\n');
            Assert.Equal(new[] { Call, Small, lines[4], bash, "" }, new[] { now[0], now[3], now[4], now[5], now[6] });
            using (var doc = JsonDocument.Parse(now[1]))
            {
                var result = doc.RootElement.GetProperty("message").GetProperty("content")[0].GetProperty("content").GetString()!;
                Assert.StartsWith(big[..4000], result);
                Assert.Contains(saved, result);
                Assert.Contains(saved, doc.RootElement.GetProperty("toolUseResult").GetProperty("stdout").GetString());
                Assert.False(doc.RootElement.GetProperty("toolUseResult").GetProperty("interrupted").GetBoolean());
            }
            using (var doc = JsonDocument.Parse(now[2]))
                Assert.Contains(saved, doc.RootElement.GetProperty("message").GetProperty("content")[0].GetProperty("content")[0].GetProperty("text").GetString());

            // The chat view shows the start of the output and where the rest is.
            var model = new TranscriptModel();
            model.Append([now[0], now[1]]);
            var call = Assert.Single(Assert.IsType<ToolGroupItem>(Assert.Single(model.Items)).Calls);
            Assert.Contains(saved, call.Result!);

            var ledger = TranscriptImages.Ledger(outputs)!;
            Assert.Equal((3, moved.BytesBefore - moved.BytesAfter), (ledger.Lines, ledger.BytesSaved));
            Assert.Null(TranscriptImages.Ledger(TranscriptImages.FolderOf(file)));
            var groups = ThreadFiles.Measure(dir, "s4");
            Assert.Equal(["Transcript", ThreadFiles.MovedOutputs], groups.Select(g => g.Name));
            Assert.Equal(0, TranscriptImages.Move(file).Outputs);
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void WithoutACompactionEverythingStays()
    {
        var dir = TempDir();
        try
        {
            var file = Path.Combine(dir, "projects", "p", "s2.jsonl");
            var text = ToolResult(Convert.ToBase64String(Png(3)), "u1") + "\r\n" + Pasted(Convert.ToBase64String(Png(4))) + "\n";
            File.WriteAllText(file, text);
            Assert.Equal(0, TranscriptImages.Move(file).Images);
            Assert.Equal(text, File.ReadAllText(file));
            Assert.False(Directory.Exists(TranscriptImages.FolderOf(file)));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
