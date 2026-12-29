using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class TranscriptForkTests
{
    static readonly string[] Lines =
    [
        """{"type":"user","uuid":"u1","sessionId":"old","message":{"content":"first"}}""",
        """{"type":"assistant","uuid":"a1","sessionId":"old","message":{"content":[{"type":"text","text":"ok"}]}}""",
        """{"type":"user","uuid":"u2","sessionId":"old","message":{"content":"second"}}""",
        """{"type":"assistant","uuid":"a2","sessionId":"old","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{}}]}}""",
        """{"type":"user","uuid":"u3","sessionId":"old","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"x"}]}}""",
    ];

    static (TranscriptFork.Made? Made, List<string> Kept) Cut(IEnumerable<string> lines, string uuid, bool before)
    {
        var source = System.Text.Encoding.UTF8.GetBytes(string.Concat(lines.Select(l => l + "\n")));
        using var output = new MemoryStream();
        var made = TranscriptFork.Write(() => new MemoryStream(source), uuid, before, "old", "new", output);
        return (made, [.. System.Text.Encoding.UTF8.GetString(output.ToArray()).Split('\n', StringSplitOptions.RemoveEmptyEntries)]);
    }

    static (string Text, IReadOnlyList<string> Files) Again(IEnumerable<string> lines, string uuid) => TranscriptFork.Again(Cut(lines, uuid, true).Made!.Message, p => "C:\\my files\\saved" + p.Ending);

    [Fact]
    public void Before_a_message_keeps_what_came_first_with_the_new_session_id()
    {
        var cut = Cut(Lines, "u2", true).Kept;
        Assert.Equal(2, cut.Count);
        Assert.All(cut, l => Assert.Contains("\"sessionId\":\"new\"", l));
    }

    [Fact]
    public void A_copied_message_says_where_it_came_from_as_Claude_Codes_own_branch_does()
    {
        const string title = """{"type":"custom-title","customTitle":"T","sessionId":"old"}""";
        var cut = Cut([title, .. Lines], "u2", false).Kept;
        // What is no message has no origin.
        Assert.Equal("""{"type":"custom-title","customTitle":"T","sessionId":"new"}""", cut[0]);
        Assert.Equal("""{"type":"user","uuid":"u1","sessionId":"new","message":{"content":"first"},"forkedFrom":{"sessionId":"old","messageUuid":"u1"}}""", cut[1]);
        Assert.Equal(["u1", "a1", "u2"], cut.Skip(1).Select(l => (string)System.Text.Json.Nodes.JsonNode.Parse(l)!["forkedFrom"]!["messageUuid"]!));
        // A fork of a fork: once, with its first origin. A message that only quotes the field is marked.
        const string quoting = """{"type":"user","uuid":"q1","sessionId":"old","message":{"content":[{"type":"x","input":{"forkedFrom":{"sessionId":"z"}}}]}}""";
        var again = Cut([cut[1].Replace("\"sessionId\":\"new\"", "\"sessionId\":\"old\"").Replace("\"forkedFrom\":{\"sessionId\":\"old\"", "\"forkedFrom\":{\"sessionId\":\"first\""), quoting], "q1", false).Kept;
        Assert.EndsWith(""","forkedFrom":{"sessionId":"first","messageUuid":"u1"}}""", again[0]);
        Assert.Equal(2, again[0].Split("forkedFrom").Length);
        Assert.EndsWith(""","forkedFrom":{"sessionId":"old","messageUuid":"q1"}}""", again[1]);
    }

    [Fact]
    public void After_a_message_includes_it()
    {
        Assert.Equal(2, Cut(Lines, "a1", false).Kept.Count);
        Assert.Equal(5, Cut(Lines, "u3", false).Kept.Count);
    }

    [Fact]
    public void A_call_without_its_result_is_dropped_and_an_unknown_message_gives_null()
    {
        Assert.Equal(3, Cut(Lines, "a2", false).Kept.Count);
        Assert.Null(Cut(Lines, "nope", true).Made);
    }

    [Fact]
    public void Before_the_first_message_nothing_is_left_to_resume_but_its_text()
    {
        Assert.False(Cut(Lines, "u1", true).Made!.Speaks);
        Assert.True(Cut(Lines, "u2", true).Made!.Speaks);
        Assert.Equal("first", Again(Lines, "u1").Text);
        Assert.Equal("", Again(Lines, "a1").Text);
        Assert.Equal("/loop 5m", Again(["""{"type":"user","uuid":"u9","message":{"content":"<command-name>/loop</command-name><command-args>5m</command-args>"}}"""], "u9").Text);
    }

    [Fact]
    public void A_message_written_again_is_forked_as_it_is_shown()
    {
        string[] lines = [.. Lines, """{"type":"user","uuid":"u2","sessionId":"old","message":{"content":"second, corrected"}}"""];
        Assert.Equal("second, corrected", Again(lines, "u2").Text);
        var kept = Cut(lines, "u2", false).Kept;
        Assert.Equal(3, kept.Count);
        Assert.Contains("second, corrected", kept[2]);
    }

    [Fact]
    public void Only_the_sessions_own_id_is_replaced()
    {
        const string line = """{"message":{"sessionId":"old","content":"see C:/x/old/images/1.png"},"uuid":"u1","type":"user","sessionId":"old"}""";
        Assert.Equal(["""{"message":{"sessionId":"old","content":"see C:/x/old/images/1.png"},"uuid":"u1","type":"user","sessionId":"new","forkedFrom":{"sessionId":"old","messageUuid":"u1"}}"""], Cut([line], "u1", false).Kept);
    }

    [Fact]
    public void A_messages_pictures_come_with_it()
    {
        const string data = """{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"/9j/AAAA"}}""";
        const string moved = """{"type":"text","text":"[image moved out of the transcript by Reframe: C:\\x\\1.png]"}""";
        static string Line(string content) => """{"type":"user","uuid":"u1","sessionId":"old","message":{"content":[""" + content + "]}}";
        var (text, files) = Again([Line(data)], "u1");
        Assert.Equal(("", "C:\\my files\\saved.jpg"), (text, Assert.Single(files)));
        (text, files) = Again([Line("""{"type":"text","text":"look at [Image #4] and [Image #5]"},""" + moved + "," + data)], "u1");
        Assert.Equal("look at image 1 and image 2", text);
        Assert.Equal(["C:\\x\\1.png", "C:\\my files\\saved.jpg"], files);
        Assert.Equal("look", Again([Line("""{"type":"text","text":"look"},""" + moved)], "u1").Text);
    }
}
