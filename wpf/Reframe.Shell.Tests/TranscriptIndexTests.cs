using System.Text;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class TranscriptIndexTests : IDisposable
{
    readonly string file = Path.Combine(Path.GetTempPath(), "reframe-index-" + Guid.NewGuid().ToString("N") + ".jsonl");

    public void Dispose() => File.Delete(file);

    static string User(string text, string ts = "2026-11-28T10:00:00Z") =>
        $"{{\"type\":\"user\",\"uuid\":\"{Guid.NewGuid()}\",\"timestamp\":\"{ts}\",\"message\":{{\"role\":\"user\",\"content\":{System.Text.Json.JsonSerializer.Serialize(text)}}}}}";

    static string Answer(string text) =>
        $"{{\"type\":\"assistant\",\"uuid\":\"{Guid.NewGuid()}\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":{System.Text.Json.JsonSerializer.Serialize(text)}}}]}}}}";

    static string ToolResult() =>
        $"{{\"type\":\"user\",\"uuid\":\"{Guid.NewGuid()}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t1\",\"content\":\"ok\"}}]}}}}";

    [Fact]
    public void Scan_gives_each_complete_line_with_its_offset()
    {
        File.WriteAllText(file, "first\r\n\nsecond\nthird-without-end");
        var seen = new List<(long, string)>();
        var end = TranscriptReader.Scan(file, 0, long.MaxValue, (at, line) => seen.Add((at, Encoding.UTF8.GetString(line))));
        Assert.Equal(new[] { (0L, "first"), (8L, "second") }, seen);
        Assert.Equal(15, end);
        seen.Clear();
        // From the middle of a line: that line is left out.
        TranscriptReader.Scan(file, 2, long.MaxValue, (at, line) => seen.Add((at, Encoding.UTF8.GetString(line))));
        Assert.Equal(new[] { (8L, "second") }, seen);
    }

    [Fact]
    public void Scan_reads_lines_longer_than_its_buffer()
    {
        var longLine = new string('x', 600 * 1024);
        File.WriteAllText(file, "a\n" + longLine + "\nb\n");
        var lengths = new List<int>();
        TranscriptReader.Scan(file, 0, long.MaxValue, (_, line) => lengths.Add(line.Length));
        Assert.Equal(new[] { 1, longLine.Length, 1 }, lengths);
    }

    [Fact]
    public void Marks_your_messages_and_where_each_turn_starts()
    {
        var lines = new[]
        {
            User("Fix the build\nplease"), Answer("Done."), ToolResult(),
            User("[Reframe scheduled task: daily (every day)]\nCheck the mail"), Answer("Nothing new."),
            User("<command-name>/compact</command-name>"),
        };
        File.WriteAllText(file, string.Join("\n", lines) + "\n");
        var index = new TranscriptIndex();
        Assert.True(index.Extend(file));
        var marks = index.Marks;
        Assert.Equal(3, marks.Count);
        Assert.Equal(0, marks[0].Offset);
        Assert.Equal("Fix the build please", marks[0].Text);
        Assert.True(marks[0].Mine);
        Assert.Equal(new DateTimeOffset(2026, 11, 28, 10, 0, 0, TimeSpan.Zero), marks[0].At);
        Assert.False(marks[1].Mine);
        Assert.Equal("/compact", marks[2].Text);
        Assert.Equal(marks[1].Offset, index.TurnAtOrBefore(marks[2].Offset - 1));
        Assert.Equal(marks[1].Offset, index.TurnAtOrAfter(marks[0].Offset + 1));
        Assert.Null(index.TurnAtOrAfter(marks[2].Offset + 1));
    }

    [Fact]
    public void Indexes_only_what_was_added_and_starts_again_when_the_file_is_rewritten()
    {
        File.WriteAllText(file, User("one") + "\n" + Answer("a") + "\n");
        var index = new TranscriptIndex();
        index.Extend(file);
        File.AppendAllText(file, User("two") + "\n");
        Assert.True(index.Extend(file));
        Assert.Equal(new[] { "one", "two" }, index.Marks.Select(m => m.Text));
        Assert.False(index.Extend(file));
        File.WriteAllText(file, User("new") + "\n");
        Assert.True(index.Extend(file));
        Assert.Equal(new[] { "new" }, index.Marks.Select(m => m.Text));
    }
}
