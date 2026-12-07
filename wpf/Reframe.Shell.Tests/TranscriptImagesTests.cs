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
            string[] lines = [ToolResult(data, "u1"), Pasted(data), Other, Compact, ToolResult(Convert.ToBase64String(Png(9)), "u4")];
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
            Assert.Equal(new[] { saved }, user.Images);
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
