using System.Text;
using System.Text.Json;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The shapes are the client's own (2.1.358, started with CLAUDE_CODE_ENABLE_TODO_TOOLS), with other texts.</summary>
public class ChecklistTests
{
    static int call;

    static string Json(object o) => JsonSerializer.Serialize(o);
    static string At(int second) => $"2026-12-01T08:{second / 60:00}:{second % 60:00}.000Z";

    static string[] Step(string tool, object input, object result, int second, bool error = false, bool side = false)
    {
        var id = "call" + ++call;
        return
        [
            Json(new { type = "assistant", isSidechain = side, timestamp = At(second), message = new { role = "assistant", content = new[] { new { type = "tool_use", id, name = tool, input } } } }),
            Json(new { type = "user", isSidechain = side, timestamp = At(second + 1), message = new { role = "user", content = new[] { new { type = "tool_result", tool_use_id = id, is_error = error, content = "said" } } }, toolUseResult = result }),
        ];
    }

    static string[] Create(string id, string subject, int second, bool side = false) =>
        Step("TaskCreate", new { subject, description = "", activeForm = "Doing " + subject }, new { task = new { id, subject } }, second, side: side);

    static string[] Update(string taskId, string status, int second, bool error = false, bool success = true) =>
        Step("TaskUpdate", new { taskId, status }, new { success, taskId }, second, error);

    static string Said(string text) => Json(new { type = "user", message = new { role = "user", content = text } });

    static string Shown(IEnumerable<string> lines)
    {
        var list = new Checklist();
        foreach (var line in lines) list.Line(Encoding.UTF8.GetBytes(line));
        return string.Join(" ", list.Steps.Select(s => $"{s.Text}:{s.State}" + (s.Took is { } t ? $":{t.TotalSeconds}s" : "")));
    }

    [Fact]
    public void Steps_go_from_pending_to_done_with_their_time()
    {
        string[] lines = [.. Create("1", "Alpha", 0), .. Create("2", "Beta", 5), .. Update("1", "in_progress", 10), .. Update("1", "completed", 70), .. Update("2", "in_progress", 80)];
        Assert.Equal("Alpha:Done:60s Beta:Running", Shown(lines));
        Assert.Equal("Alpha:Running Beta:Pending", Shown(lines[..6]));
        // Its call is there, its result is not yet.
        Assert.Equal("Alpha:Running Beta:Pending", Shown(lines[..7]));
    }

    [Fact]
    public void A_change_that_was_refused_did_not_happen()
    {
        Assert.Equal("Alpha:Pending", Shown([.. Create("1", "Alpha", 0), .. Update("1", "completed", 10, error: true), .. Update("1", "completed", 20, success: false)]));
    }

    [Fact]
    public void Deleted_steps_go_and_a_new_list_replaces_the_old_one()
    {
        string[] first = [.. Create("1", "Alpha", 0), .. Create("2", "Beta", 5), .. Update("2", "deleted", 8)];
        Assert.Equal("Alpha:Pending", Shown(first));
        Assert.Equal("Gamma:Pending", Shown([.. first, .. Create("1", "Gamma", 20)]));
    }

    [Fact]
    public void A_finished_list_shows_until_you_write()
    {
        string[] done = [.. Create("1", "Alpha", 0), .. Update("1", "completed", 10)];
        Assert.Equal("Alpha:Done", Shown(done));
        Assert.Equal("", Shown([.. done, Said("thanks")]));
        Assert.Equal("Beta:Pending", Shown([.. done, Said("more"), .. Create("2", "Beta", 60)]));
        // One still open stays, whatever you write.
        Assert.Equal("Alpha:Pending", Shown([.. Create("1", "Alpha", 0), Said("and?")]));
    }

    [Fact]
    public void A_finished_step_worked_on_again_brings_its_list_back()
    {
        string[] lines = [.. Create("1", "Alpha", 0), .. Update("1", "completed", 10), Said("once more"), .. Update("1", "in_progress", 20)];
        Assert.Equal("", Shown(lines[..5]));
        Assert.Equal("Alpha:Running", Shown(lines));
        Assert.Equal("Alpha:Done:5s", Shown([.. lines, .. Update("1", "completed", 25)]));
    }

    [Fact]
    public void Blanks_in_the_transcripts_lines_change_nothing() =>
        Assert.Equal("", Shown([.. Create("1", "Alpha", 0), .. Update("1", "completed", 10), """{ "type" : "user", "message" : { "role" : "user", "content" : "thanks" } }"""]));

    [Fact]
    public void A_subagents_list_is_its_own() => Assert.Equal("Alpha:Pending", Shown([.. Create("1", "Alpha", 0), .. Create("1", "Theirs", 5, side: true)]));
}
