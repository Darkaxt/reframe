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
        """{"type":"user","uuid":"UUID","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"DATA"}}]}]},"toolUseResult":{"type":"image","file":{"base64":"DATA","type":"image/png","originalSize":4000}}}"""
            .Replace("UUID", uuid).Replace("DATA", data);

    /// <summary>A line Reframe must copy byte for byte, with characters a reserializer would escape.</summary>
    const string Other = "{\"type\":\"assistant\",\"uuid\":\"x\",\"message\":{\"content\":\"caf\u00e9 \u2028 <tag>\"}}";

    [Fact]
    public void MovesToolResultImagesBeforeTheLastCompactionOnceEach()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-images-" + Guid.NewGuid().ToString("N"));
        var project = Path.Combine(dir, "projects", "p");
        Directory.CreateDirectory(project);
        try
        {
            var png = Png(7);
            var data = Convert.ToBase64String(png);
            var pasted = """{"type":"user","uuid":"u2","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"DATA"}}]}}""".Replace("DATA", data);
            var compact = """{"type":"system","subtype":"compact_boundary","uuid":"u3"}""";
            var after = ToolResult(Convert.ToBase64String(Png(9)), "u4");
            string[] lines = [ToolResult(data, "u1"), pasted, Other, compact, after];
            var file = Path.Combine(project, "s1.jsonl");
            File.WriteAllText(file, string.Join("\n", lines) + "\n");

            var moved = TranscriptImages.Move(file);

            Assert.Equal(2, moved.Images);
            Assert.Equal(1, moved.Files);
            Assert.Equal(1, moved.LinesChanged);
            Assert.True(moved.BytesBefore - moved.BytesAfter > 2 * data.Length - 1000);
            var now = File.ReadAllText(file).Split('\n');
            Assert.Equal(6, now.Length);
            Assert.Equal(lines[1..], now[1..5]);
            Assert.DoesNotContain(data, now[0]);
            using var doc = JsonDocument.Parse(now[0]);
            var root = doc.RootElement;
            Assert.Equal("u1", root.GetProperty("uuid").GetString());
            var block = root.GetProperty("message").GetProperty("content")[0].GetProperty("content")[0];
            Assert.Equal("text", block.GetProperty("type").GetString());
            var saved = Assert.Single(Directory.GetFiles(TranscriptImages.FolderOf(file)));
            Assert.Contains(saved, block.GetProperty("text").GetString());
            Assert.Equal(TranscriptImages.Marker + saved, root.GetProperty("toolUseResult").GetProperty("file").GetProperty("base64").GetString());
            Assert.Equal(png, File.ReadAllBytes(saved));
            Assert.EndsWith(".png", saved);

            var again = TranscriptImages.Move(file);
            Assert.Equal(0, again.Images);
            Assert.False(File.Exists(file + ".reframe-images"));

            var groups = ThreadFiles.Measure(dir, "s1");
            Assert.Equal(["Transcript", "Moved images"], groups.Select(g => g.Name));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void LeavesATranscriptWithoutImagesAlone()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-images-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        try
        {
            var file = Path.Combine(dir, "s.jsonl");
            var text = """{"type":"user","message":{"content":"hi"}}""" + "\r\n" + new string('x', 5000) + "\n";
            File.WriteAllText(file, text);
            var moved = TranscriptImages.Move(file);
            Assert.Equal(0, moved.Images);
            Assert.Equal(text, File.ReadAllText(file));
            Assert.False(Directory.Exists(TranscriptImages.FolderOf(file)));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
