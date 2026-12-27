using System.Text.Json;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>From the transcript's lines to the turns the chat view draws.</summary>
public class ChatTurnsTests
{
    static string Json(object o) => JsonSerializer.Serialize(o);
    static string You(string uuid, string text, bool meta = false) => Json(new { type = "user", uuid, isMeta = meta, timestamp = "2026-12-01T08:00:00.000Z", message = new { role = "user", content = text } });
    static string Said(string uuid, string text) => Json(new { type = "assistant", uuid, message = new { role = "assistant", content = new[] { new { type = "text", text } } } });
    static string Ran(string uuid, string id, string command) => Json(new { type = "assistant", uuid, message = new { role = "assistant", content = new[] { new { type = "tool_use", id, name = "Bash", input = new { command, description = "why" } } } } });
    static string Result(string id, string text, bool error = false) => Json(new { type = "user", uuid = "r" + id, message = new { role = "user", content = new[] { new { type = "tool_result", tool_use_id = id, is_error = error, content = text } } } });
    static string MidTurn(string uuid, string prompt, string mode = "prompt") => Json(new { type = "attachment", uuid, timestamp = "2026-12-01T08:01:00.000Z", attachment = new { type = "queued_command", prompt, commandMode = mode } });

    static TranscriptModel Model(params string[] lines)
    {
        var model = new TranscriptModel();
        model.Append(lines);
        Assert.Equal(0, model.MalformedLines);
        return model;
    }

    static string Shown(ChatTurn turn) => string.Join(" ", new[] { turn.Ask?.Text ?? "-" }.Concat(turn.Steps.Select(s => s switch
    {
        ToolGroupItem g => $"[{g.Calls.Count}]",
        AssistantTextItem a => (a.Error is null ? "~" : "!") + a.Text,
        UserMessageItem u => "note:" + u.Text,
        _ => s.Kind.ToString(),
    })).Concat(turn.Answer.Select(a => "=" + a.Text)).Append(turn.Interrupted ? "interrupted" : "").Append(turn.WentOn ? "went on" : "").Where(s => s.Length > 0));

    static string[] Turns(params string[] lines) => [.. ChatTurns.Build(Model(lines).Items).Select(Shown)];

    [Fact]
    public void Prose_is_the_answer_only_when_no_step_follows()
    {
        Assert.Equal(["go ~first [1] =done =and more"], Turns(You("u", "go"), Said("a", "first"), Ran("b", "1", "ls"), Said("c", "done"), Said("d", "and more")));
        Assert.Equal(["go ~first [1]"], Turns(You("u", "go"), Said("a", "first"), Ran("b", "1", "ls")));
    }

    [Fact]
    public void An_interruption_marks_its_turn_and_is_none_of_its_own() =>
        Assert.Equal(["go [1] interrupted", "again"], Turns(You("u", "go"), Ran("b", "1", "ls"), You("i", "[Request interrupted by user]"), You("v", "again")));

    [Fact]
    public void A_message_written_while_it_worked_is_shown_and_a_background_notice_starts_no_turn()
    {
        Assert.Equal(["go [1] went on", "also this =ok"], Turns(You("u", "go"), Ran("b", "1", "ls"), MidTurn("q", "also this"), Said("a", "ok")));
        const string notice = "<task-notification><summary>Build ended</summary></task-notification>";
        Assert.Equal(["go ~x note:" + notice + " =ok"], Turns(You("u", "go"), Said("x", "x"), MidTurn("q", notice, "task-notification"), Said("a", "ok")));
    }

    [Fact]
    public void What_the_client_adds_for_the_model_is_not_your_message() =>
        Assert.Equal(["go =ok"], Turns(You("u", "go"), You("m", "Base directory for this skill: x", meta: true), Said("a", "ok")));

    [Fact]
    public void Of_repeated_attempts_the_last_failure_is_shown()
    {
        static string Step(int n, string type, object more) => Json(more is string s ? type == "ERROR_MESSAGE" ? new { step_index = n, type, error = s } : (object)new { step_index = n, type, content = s } : more);
        Assert.Equal(["go !attempt 2"], Turns(Step(1, "USER_INPUT", "go"), Step(2, "ERROR_MESSAGE", "attempt 1"), Step(3, "ERROR_MESSAGE", "attempt 2")));
    }

    [Fact]
    public void A_line_written_again_replaces_its_rows_in_place()
    {
        var model = Model(You("u", "go"), Said("a", "half"), Ran("b", "1", "ls"), Result("1", "out"), Said("c", "end"));
        model.Append([Said("a", "whole"), Ran("b", "1", "ls -a")]);
        Assert.Equal("go ~whole [1] =end", Shown(Assert.Single(ChatTurns.Build(model.Items))));
        var call = model.Items.OfType<ToolGroupItem>().Single().Calls[0];
        Assert.Equal(("ls -a", "out"), (call.Summary, call.Result));
        model.Append([Result("1", "Exit code 2\nno such file", error: true)]);
        Assert.Equal((2, "no such file"), (call.ExitCode, call.ErrorLine));
    }

    [Fact]
    public void Lines_without_an_id_do_not_collide()
    {
        static string NoId(string text) => Json(new { type = "assistant", message = new { role = "assistant", content = text } });
        var items = Model(NoId("one"), NoId("two")).Items;
        Assert.Equal(2, items.Select(i => i.Key).Distinct().Count());
    }

    [Fact]
    public void A_calls_whole_input_is_kept()
    {
        var command = "echo " + new string('x', 30_000) + " END";
        var call = Model(You("u", "go"), Ran("b", "1", command)).Items.OfType<ToolGroupItem>().Single().Calls[0];
        Assert.Equal(command + "\ndescription: why", call.Input);
        Assert.True(call.Summary.Length < 300);
    }

    [Fact]
    public void The_clients_queue_is_known()
    {
        static string Queue(string operation, string content) => Json(new { type = "queue-operation", operation, timestamp = "2026-12-01T08:00:00.000Z", content });
        var model = Model(You("u", "go"), Queue("enqueue", "one"), Queue("enqueue", "two"), Queue("remove", "one"));
        Assert.Equal(["two"], model.Queued.Select(q => q.Text));
    }

    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void A_change_far_before_the_end_is_noticed(bool grows)
    {
        var file = Path.Combine(Path.GetTempPath(), $"reframe-tail-{Guid.NewGuid():N}.jsonl");
        try
        {
            var rest = string.Concat(Enumerable.Range(0, 20_000).Select(n => $"line {n:00000}\n"));
            File.WriteAllText(file, "first\n" + rest);
            var tail = new TranscriptTail();
            Assert.Equal(20_001, tail.Read(file).Lines.Count);
            File.WriteAllText(file, "FIRST\n" + rest + (grows ? "more\n" : ""));
            File.SetLastWriteTimeUtc(file, DateTime.UtcNow.AddSeconds(5));
            Assert.True(tail.Read(file).WasReset);
            Assert.Equal("FIRST", tail.Read(file).Lines[0]);
        }
        finally
        {
            File.Delete(file);
        }
    }

    [Fact]
    public void Another_file_or_another_text_does_not_continue_the_one_before()
    {
        var file = Path.Combine(Path.GetTempPath(), $"reframe-stamp-{Guid.NewGuid():N}.jsonl");
        try
        {
            File.WriteAllText(file, "one\n");
            var before = TranscriptHistory.StampOf(file);
            Assert.True(TranscriptHistory.StampOf(file).Continues(before));
            File.AppendAllText(file, "two\n");
            var longer = TranscriptHistory.StampOf(file);
            Assert.True(longer.Continues(before));
            File.SetLastWriteTimeUtc(file, DateTime.UtcNow.AddSeconds(5));
            Assert.False(TranscriptHistory.StampOf(file).Continues(longer));
            File.WriteAllText(file + ".new", "ONE\ntwo\nthree\n");
            File.Move(file + ".new", file, overwrite: true);
            Assert.False(TranscriptHistory.StampOf(file).Continues(longer));
        }
        finally
        {
            File.Delete(file);
        }
    }

    [Fact]
    public void A_line_is_found_whole_from_any_place_in_it()
    {
        var text = "one\n" + new string('x', 200_000) + "\nlast\nhalf";
        using var stream = new MemoryStream(System.Text.Encoding.UTF8.GetBytes(text));
        Assert.Equal((0, 4, 4), (TranscriptReader.LineStart(stream, 3), TranscriptReader.LineStart(stream, 4), TranscriptReader.LineStart(stream, 150_000)));
        Assert.Equal(-1, TranscriptReader.LineStart(stream, 150_000, most: 70_000));
        Assert.Equal(200_010, TranscriptReader.LineStart(stream, stream.Length));
        Assert.Equal((4, 200_005, stream.Length), (TranscriptReader.LineEnd(stream, 4), TranscriptReader.LineEnd(stream, 5), TranscriptReader.LineEnd(stream, 200_012)));
    }

    [Fact]
    public void Two_messages_taken_together_are_one_submission() => Assert.Equal(["one went on", "two =ok"], Turns(You("u", "one"), You("v", "two"), Said("a", "ok")));

    [Fact]
    public void A_transcript_written_anew_at_the_same_length_is_read_again()
    {
        var file = Path.Combine(Path.GetTempPath(), $"reframe-tail-{Guid.NewGuid():N}.jsonl");
        try
        {
            var tail = new TranscriptTail();
            File.WriteAllText(file, "aaaa\nbbbb\n");
            Assert.Equal(["aaaa", "bbbb"], tail.Read(file).Lines);
            Assert.Empty(tail.Read(file).Lines);
            File.AppendAllText(file, "cccc\ndd");
            Assert.Equal(["cccc"], tail.Read(file).Lines);
            File.WriteAllText(file, "aaaa\nbbbb\nCCCC\ndd");
            File.SetLastWriteTimeUtc(file, DateTime.UtcNow.AddSeconds(5));
            Assert.True(tail.Read(file).WasReset);
            Assert.Equal(["aaaa", "bbbb", "CCCC"], tail.Read(file).Lines);
            File.WriteAllText(file, "aaaa\n");
            Assert.True(tail.Read(file).WasReset);
        }
        finally
        {
            File.Delete(file);
        }
    }
}
