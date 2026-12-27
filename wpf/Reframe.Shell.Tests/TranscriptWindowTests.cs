using System.Text;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>Where the loaded end of a transcript starts, and that finding it ends.</summary>
public class TranscriptWindowTests
{
    const int Chunk = 1024 * 1024;

    /// <summary>A transcript that fails the test when more of it is read than that should take.</summary>
    sealed class Counted(string text, long most) : MemoryStream(Encoding.UTF8.GetBytes(text))
    {
        long read;

        int Count(int n) => (read += Math.Max(n, 1)) > most ? throw new InvalidOperationException($"read more than {most} bytes") : n;
        // The other Read comes here too in a class made from this one.
        public override int Read(byte[] buffer, int offset, int count) => Count(base.Read(buffer, offset, count));
        public override int ReadByte()
        {
            Count(1);
            return base.ReadByte();
        }
    }

    const string Book = "{\"type\":\"mode\"}\n", Ask = "{\"type\":\"user\",\"uuid\":\"u\",\"message\":{\"role\":\"user\",\"content\":\"Run it.\"}}\n";
    static string Call(string id) => "{\"type\":\"assistant\",\"uuid\":\"c" + id + "\",\"message\":{\"id\":\"m\",\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"" + id + "\",\"name\":\"Bash\",\"input\":{}}]}}\n";
    static string Result(string id, int size) => "{\"type\":\"user\",\"uuid\":\"r" + id + "\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"" + id + "\",\"content\":\"" + new string('x', size) + "\"}]}}\n";

    static TranscriptWindow? End(Stream stream, bool whole = false, bool quick = false, long most = Chunk) =>
        TranscriptWindow.LoadEnd(stream, stream.Length - 1000, stream.Length, whole, 1000, most, quick);

    [Theory]
    [InlineData("")]
    [InlineData("\n")]
    [InlineData("\r\n\n")]
    [InlineData("\n" + Book)]
    public void A_transcript_without_a_message_is_read_once(string text)
    {
        foreach (var quick in new[] { false, true })
        {
            var window = End(new Counted(text, 1000), quick: quick)!;
            Assert.Equal((0, text.Length), (window.First, window.End));
            Assert.Empty(ChatTurns.Build(window.Model.Items));
        }
    }

    [Fact]
    public void A_blank_start_does_not_keep_it_looking()
    {
        var text = "\n" + string.Concat(Enumerable.Repeat(Book, 500));
        Assert.Equal(0, End(new Counted(text, 200_000))!.First);
    }

    [Fact]
    public void Without_anything_to_show_it_stops_at_the_most_and_the_rest_can_be_loaded()
    {
        var text = Ask + string.Concat(Enumerable.Range(0, 60).Select(n => Result("gone" + n, 100_000)));
        using var stream = new Counted(text, 12 * Chunk);
        var window = End(stream)!;
        Assert.InRange(window.End - window.First, Chunk, Chunk + 110_000);
        Assert.Equal(text.Length, window.End);
        Assert.Null(End(new Counted(text, 12 * Chunk), quick: true));
        using var again = new MemoryStream(Encoding.UTF8.GetBytes(text));
        // The next part before it ends where this one starts, and in the end the message is there.
        Assert.Equal(window.First, TranscriptWindow.Load(again, window.First - Chunk, window.First).End);
        Assert.Single(ChatTurns.Build(TranscriptWindow.Load(again, 0, window.First).Model.Items));
    }

    [Fact]
    public void An_end_starts_where_the_calls_of_its_results_are()
    {
        var text = string.Concat(Enumerable.Repeat(Book, 500)) + Ask + Call("a") + Result("a", 300_000) + Call("b");
        var window = End(new Counted(text, 4 * Chunk), whole: true)!;
        Assert.Equal(0, window.Model.ResultsAlone);
        Assert.NotNull(ChatTurns.Build(window.Model.Items)[0].Ask);
        // A call that is nowhere: the part with a turn does, with no more read than the most.
        text = string.Concat(Enumerable.Repeat(Book, 200_000)) + Result("gone", 10) + Call("b");
        window = End(new Counted(text, 12 * Chunk))!;
        Assert.Single(ChatTurns.Build(window.Model.Items));
        Assert.InRange(window.End - window.First, 1, Chunk + 1000);
    }

    [Fact]
    public void What_is_too_much_at_once_is_not_read_at_once()
    {
        var text = Ask + Result("gone", 3 * Chunk) + Call("b");
        Assert.Null(End(new Counted(text, 2 * Chunk), quick: true));
    }
}
