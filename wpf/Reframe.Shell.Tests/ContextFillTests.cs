using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class ContextFillTests
{
    const string Main = """{"type":"assistant","timestamp":"2026-12-07T14:42:57Z","message":{"usage":{"input_tokens":8,"cache_read_input_tokens":100000,"cache_creation_input_tokens":15900}}}""";
    const string Side = """{"type":"assistant","isSidechain":true,"message":{"usage":{"input_tokens":5,"cache_read_input_tokens":177000}}}""";
    const string Compact = """{"type":"system","subtype":"compact_boundary","timestamp":"2026-12-07T14:42:22Z","compactMetadata":{"trigger":"auto","preTokens":239173,"postTokens":50961}}""";

    [Fact]
    public void ReadsTheLastMainRequestNotASubagents()
    {
        var fill = ContextFill.FromLines([Compact, Main, Side, """{"type":"user","message":{"content":"hi"}}"""], 272_000);
        Assert.NotNull(fill);
        Assert.Equal(115_908, fill.Tokens);
        Assert.Equal("43%", fill.Short);
        Assert.Contains("272k auto-compaction window", fill.Describe());
    }

    [Fact]
    public void AfterACompactionWithoutARequestTakesWhatItLeft()
    {
        var fill = ContextFill.FromLines([Main, Compact], null);
        Assert.Equal(50_961, fill!.Tokens);
        Assert.Null(fill.Percent);
        Assert.Equal("51k", fill.Short);
    }

    [Fact]
    public void NothingWithoutUsage()
    {
        Assert.Null(ContextFill.FromLines(["""{"type":"user"}""", "not json at all, but long enough"], 272_000));
    }

    [Fact]
    public void ReadsTheTailOfATranscriptAndTheCompactionWindow()
    {
        var dir = Path.Combine(Path.GetTempPath(), "reframe-ctx-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        try
        {
            var file = Path.Combine(dir, "t.jsonl");
            File.WriteAllText(file, new string('x', ContextFill.TailBytes) + "\n" + Main + "\n");
            Assert.Equal(115_908, ContextFill.Read(file, null)!.Tokens);
            var session = Path.Combine(dir, "s-1.json");
            File.WriteAllText(Path.Combine(dir, "settings.json"), """{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"272000"}}""");
            Assert.Equal(272_000, ContextFill.CompactWindow(session, dir));
            // A ChatGPT thread's own window, from the session settings Reframe started it with, comes first.
            File.WriteAllText(session, """{"hooks":{},"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"500000"}}""");
            Assert.Equal(500_000, ContextFill.CompactWindow(session, dir));
            File.WriteAllText(session, """{"hooks":{}}""");
            File.WriteAllText(Path.Combine(dir, "settings.json"), """{"env":{}}""");
            if (Environment.GetEnvironmentVariable("CLAUDE_CODE_AUTO_COMPACT_WINDOW") is null)
            {
                Assert.Null(ContextFill.CompactWindow(session, dir));
                Assert.Null(ContextFill.CompactWindow(null, dir));
            }
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
