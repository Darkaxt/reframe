using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class TranscriptImageTests
{
    [Fact]
    public void A_pasted_image_keeps_its_data()
    {
        var m = new TranscriptModel();
        m.Append(["""{"type":"user","uuid":"u1","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},{"type":"text","text":"look"}]}}"""]);
        var user = Assert.IsType<UserMessageItem>(Assert.Single(m.Items));
        Assert.Equal([new ChatPicture("AAAA")], user.Images);
        Assert.Contains("look", user.Text);
    }

    [Fact]
    public void A_system_line_without_content_is_bare()
    {
        var m = new TranscriptModel();
        m.Append(["""{"type":"system","subtype":"turn_duration","uuid":"s1"}""", """{"type":"system","content":"heads up","uuid":"s2"}"""]);
        Assert.True(Assert.IsType<SystemNoticeItem>(m.Items[0]).Bare);
        Assert.False(Assert.IsType<SystemNoticeItem>(m.Items[1]).Bare);
    }
}

public class TranscriptDiffTests
{
    [Fact]
    public void An_edit_keeps_its_removed_and_added_lines()
    {
        var m = new TranscriptModel();
        m.Append(["""{"type":"assistant","uuid":"a","message":{"content":[{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"x.cs","old_string":"a\nb","new_string":"c"}}]}}"""]);
        var call = Assert.Single(Assert.IsType<ToolGroupItem>(Assert.Single(m.Items)).Calls);
        Assert.Equal(["-a", "-b", "+c"], call.Diff);
        Assert.False(call.Succeeded);
    }

    [Fact]
    public void A_long_edit_counts_all_its_lines_and_a_failed_one_did_not_succeed()
    {
        var old = string.Join("\\n", Enumerable.Range(0, 150).Select(i => "o" + i));
        var now = string.Join("\\n", Enumerable.Range(0, 150).Select(i => "n" + i));
        var m = new TranscriptModel();
        m.Append([
            """{"type":"assistant","uuid":"a","message":{"content":[{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"x.cs","old_string":"OLD","new_string":"NEW"}},{"type":"tool_use","id":"f","name":"Edit","input":{"file_path":"y.cs","old_string":"a","new_string":"b"}}]}}"""
                .Replace("OLD", old).Replace("NEW", now),
            """{"type":"user","uuid":"r","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"ok"},{"type":"tool_result","tool_use_id":"f","is_error":true,"content":"String to replace not found"}]}}""",
        ]);
        var calls = m.Items.OfType<ToolGroupItem>().SelectMany(g => g.Calls).ToList();
        Assert.Equal((300, 150, 150, true), (calls[0].Diff.Count, calls[0].Added, calls[0].Removed, calls[0].Succeeded));
        Assert.False(calls[1].Succeeded);
    }
}
