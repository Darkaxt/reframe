using System.Text;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public sealed class PromptHistoryTests : IDisposable
{
    readonly string dir = Path.Combine(Path.GetTempPath(), "reframe-history-" + Guid.NewGuid().ToString("N"));
    string File_ => Path.Combine(dir, PromptHistory.FileName);

    public PromptHistoryTests() => Directory.CreateDirectory(dir);

    public void Dispose()
    {
        try { Directory.Delete(dir, true); } catch (IOException) { }
    }

    static string Entry(string display, string? pasted = null) =>
        "{\"display\":" + System.Text.Json.JsonSerializer.Serialize(display)
        + (pasted is null ? ",\"pastedContents\":{}" : ",\"pastedContents\":{\"1\":{\"id\":1,\"type\":\"text\",\"content\":" + System.Text.Json.JsonSerializer.Serialize(pasted) + "}}")
        + ",\"timestamp\":1,\"project\":\"C:\\\\p\",\"sessionId\":\"s\"}";

    [Theory]
    [InlineData("[message from the Reframe thread \"A\" (claude)]\nhi", true)]
    [InlineData("[Reframe scheduled task: x (1)]\ngo", true)]
    [InlineData("[Reframe: ended 2 threads]", true)]
    [InlineData("[opened by the Reframe thread \"A\"]", true)]
    [InlineData("[woken by the Reframe thread \"A\"]", true)]
    [InlineData("[Image #1] what is this", false)]
    [InlineData("/rename x", false)]
    [InlineData("fix [Reframe stuff]", false)]
    public void Knows_Reframes_messages(string prompt, bool reframes) => Assert.Equal(reframes, PromptHistory.IsReframes(prompt));

    [Theory]
    [InlineData("\n")]
    [InlineData("\r\n")]
    public void Takes_out_Reframes_messages_and_keeps_the_rest_byte_for_byte(string eol)
    {
        var kept = new[]
        {
            Entry("hello ünïcode"),
            Entry("[Image #1] look"),
            Entry("[Pasted text #1 +4 lines]", "my own long text"),
            "not json at all \"display\":\"[Reframe",
            Entry("/model opus"),
        };
        var lines = new[]
        {
            kept[0], Entry("[message from the Reframe thread \"A\" (claude)]\nreport"), kept[1],
            Entry("[Reframe: ended 1 thread]"), kept[2], Entry("[Pasted text #2 +9 lines]", "[Reframe scheduled task: t (1)]\nlong"),
            kept[3], kept[4],
        };
        File.WriteAllText(File_, string.Join(eol, lines) + eol, new UTF8Encoding(false));

        Assert.Equal(3, PromptHistory.Prune(File_));

        Assert.Equal(Encoding.UTF8.GetBytes(string.Join(eol, kept) + eol), File.ReadAllBytes(File_));
        Assert.False(File.Exists(File_ + ".reframe"));
        Assert.False(Directory.Exists(File_ + ".lock"));
    }

    [Fact]
    public void Keeps_a_last_line_without_an_ending()
    {
        File.WriteAllText(File_, Entry("[Reframe: x]") + "\n" + Entry("mine"));
        Assert.Equal(1, PromptHistory.Prune(File_));
        Assert.Equal(Entry("mine"), File.ReadAllText(File_));
    }

    [Fact]
    public void Leaves_a_file_without_Reframes_messages_untouched()
    {
        File.WriteAllText(File_, Entry("mine") + "\n");
        var written = new DateTime(2020, 1, 1, 0, 0, 0, DateTimeKind.Utc);
        File.SetLastWriteTimeUtc(File_, written);

        Assert.Equal(0, PromptHistory.Prune(File_));
        Assert.Equal(written, File.GetLastWriteTimeUtc(File_));
        Assert.False(File.Exists(File_ + ".reframe"));
    }

    [Fact]
    public void Waits_while_Claude_Code_holds_the_lock()
    {
        var text = Entry("[Reframe: x]") + "\n";
        File.WriteAllText(File_, text);
        Directory.CreateDirectory(File_ + ".lock");

        Assert.Equal(0, PromptHistory.Prune(File_));
        Assert.Equal(text, File.ReadAllText(File_));
        Assert.True(Directory.Exists(File_ + ".lock"));
    }

    [Fact]
    public void Does_nothing_without_a_file() => Assert.Equal(0, PromptHistory.Prune(File_));
}
