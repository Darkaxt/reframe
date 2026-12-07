using System.Text;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class TranscriptHistoryTests
{
    static string TempDir()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-history-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(Path.Combine(dir, "projects", "p"));
        return dir;
    }

    static string Parent(string? parent) => parent is null ? "null" : "\"" + parent + "\"";

    static string User(string uuid, string? parent, string text) =>
        "{\"type\":\"user\",\"uuid\":\"" + uuid + "\",\"parentUuid\":" + Parent(parent)
        + ",\"timestamp\":\"2026-12-01T10:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"" + text + "\"}}";

    static string Assistant(string uuid, string? parent) =>
        "{\"type\":\"assistant\",\"uuid\":\"" + uuid + "\",\"parentUuid\":" + Parent(parent)
        + ",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}";

    static string Boundary(string metadata) =>
        "{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"uuid\":\"b\",\"parentUuid\":null,\"compactMetadata\":" + metadata + "}";

    static string Title(string title) => "{\"type\":\"custom-title\",\"sessionId\":\"s\",\"customTitle\":\"" + title + "\"}";

    static string Snapshot(string messageId) => "{\"type\":\"file-history-snapshot\",\"messageId\":\"" + messageId + "\",\"snapshot\":{}}";

    const string Progress = """{"type":"progress","data":{}}""";
    const string Unknown = """{"type":"something-new","value":1}""";
    const string NotJson = "not json at all";

    static (string File, long Boundary) Write(string dir, string[] lines, int boundaryLine)
    {
        var file = Path.Combine(dir, "projects", "p", "s.jsonl");
        File.WriteAllText(file, string.Join("\n", lines) + "\n");
        long offset = lines.Take(boundaryLine).Sum(l => Encoding.UTF8.GetByteCount(l) + 1);
        return (file, offset);
    }

    static bool[] Bits(System.Collections.BitArray plan) => plan.Cast<bool>().ToArray();

    [Fact]
    public void KeepsWhatClaudeCodeStillReads()
    {
        var dir = TempDir();
        try
        {
            string[] lines =
            [
                User("u1", null, "first"),          // 0 goes
                Snapshot("u1"),                      // 1 goes with u1
                Assistant("a1", "u1"),               // 2 stays: the parent of a line after the compaction
                Title("old"),                        // 3 goes: a newer title follows
                User("u2", "a1", "kept"),            // 4 stays: preserved
                Snapshot("u2"),                      // 5 stays with u2
                Progress,                            // 6 goes
                Unknown,                             // 7 stays
                NotJson,                             // 8 stays
                """{"type":"cost-state","costUsd":1}""", // 9 stays: invalid, so never dropped
                Boundary("""{"preservedMessages":{"uuids":["u2"]}}"""),
                Assistant("a2", "a1"),
                Title("new"),
            ];
            var (file, boundary) = Write(dir, lines, 10);
            var plan = TranscriptKeep.Plan(file, boundary);
            Assert.NotNull(plan);
            Assert.Equal([true, true, false, true, false, false, true, false, false, false], Bits(plan));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void WalksThePreservedSegmentAndGivesUpOnAMissingMessage()
    {
        var dir = TempDir();
        try
        {
            string[] lines = [User("u1", null, "one"), Assistant("a1", "u1"), User("u2", "a1", "two"), Assistant("a2", "u2"), Boundary("""{"preservedSegment":{"headUuid":"u2","tailUuid":"a2"}}""")];
            var (file, boundary) = Write(dir, lines, 4);
            Assert.Equal([true, true, false, false], Bits(TranscriptKeep.Plan(file, boundary)!));

            lines[4] = Boundary("""{"preservedMessages":{"uuids":["u2","gone"]}}""");
            (file, boundary) = Write(dir, lines, 4);
            Assert.Null(TranscriptKeep.Plan(file, boundary));

            lines[4] = Boundary("""{"preservedSegment":{"headUuid":"gone","tailUuid":"a2"}}""");
            (file, boundary) = Write(dir, lines, 4);
            Assert.Null(TranscriptKeep.Plan(file, boundary));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void MovesTheUnreadConversationToTheHistory()
    {
        var dir = TempDir();
        try
        {
            string[] lines =
            [
                User("u1", null, "first question"),
                Assistant("a1", "u1"),
                Title("old"),
                User("u2", "a1", "kept"),
                Boundary("""{"preservedMessages":{"uuids":["u2"]}}"""),
                Assistant("a2", "a1"),
                Title("new"),
            ];
            var (file, _) = Write(dir, lines, 4);
            var original = File.ReadAllText(file);

            var moved = TranscriptImages.Move(file);

            Assert.Equal(2, moved.LinesHistory);
            var history = TranscriptHistory.FileOf(file);
            Assert.Equal(lines[0] + "\n" + lines[2] + "\n", File.ReadAllText(history));
            Assert.Equal(string.Join("\n", lines[1], lines[3], lines[4], lines[5], lines[6]) + "\n", File.ReadAllText(file));
            Assert.Equal(original.Length, TranscriptHistory.Length(file));
            Assert.False(File.Exists(file + ".reframe-history"));

            // Read as one: the history first, then the transcript.
            using (var joined = TranscriptHistory.Open(file))
            {
                Assert.Equal(original.Length, joined.Length);
                Assert.Equal(File.ReadAllText(history) + File.ReadAllText(file), new StreamReader(joined).ReadToEnd());
                joined.Position = lines[0].Length - 3; // across the split
                var buffer = new byte[lines[0].Length + 10];
                var read = 0;
                int n;
                while (read < buffer.Length && (n = joined.Read(buffer, read, buffer.Length - read)) > 0) read += n;
                Assert.Equal((lines[0] + "\n" + lines[2] + "\n" + lines[1])[(lines[0].Length - 3)..][..buffer.Length], Encoding.UTF8.GetString(buffer));
            }

            var index = File.ReadAllText(Path.Combine(TranscriptHistory.FolderOf(file), TranscriptImages.IndexFile));
            Assert.Contains("lines 1 to 2", index);
            Assert.Contains("line 1 · you: first question", index);

            var groups = ThreadFiles.Measure(dir, "s");
            Assert.Equal(["Transcript", ThreadFiles.MovedHistory], groups.Select(g => g.Name));

            // Nothing more goes, and a later compaction appends to the same history.
            Assert.Equal(0, TranscriptImages.Move(file).LinesHistory);
            File.AppendAllText(file, string.Join("\n", User("u3", "a2", "second question"), Boundary("""{"preservedMessages":{"uuids":["u3"]}}"""), Assistant("a3", "u3")) + "\n");
            var again = TranscriptImages.Move(file);
            Assert.True(again.LinesHistory >= 3);
            var historyLines = File.ReadAllLines(history);
            Assert.Equal([lines[0], lines[2]], historyLines[..2]);
            Assert.Contains("lines 3 to", File.ReadAllText(Path.Combine(TranscriptHistory.FolderOf(file), TranscriptImages.IndexFile)));
            Assert.Contains(User("u3", "a2", "second question"), File.ReadAllText(file));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }

    [Fact]
    public void AppendCanBeUndone()
    {
        var dir = TempDir();
        try
        {
            var file = Path.Combine(dir, "projects", "p", "s.jsonl");
            File.WriteAllText(file, "x\n");
            var part = Path.Combine(dir, "part");
            File.WriteAllText(part, "one\ntwo\n");
            Assert.Equal(0, TranscriptHistory.Append(file, part));
            var was = TranscriptHistory.Append(file, part);
            Assert.Equal(8, was);
            Assert.Equal(4, TranscriptHistory.LineCount(file));
            TranscriptHistory.Undo(file, was);
            Assert.Equal("one\ntwo\n", File.ReadAllText(TranscriptHistory.FileOf(file)));
            Assert.Equal(10, TranscriptHistory.Length(file));
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
