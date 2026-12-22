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
        Assert.Equal(["AAAA"], user.Images);
        Assert.Contains("look", user.Text);
    }

    [Fact]
    public void Inline_images_never_become_paths_and_unsupported_sources_are_visible_without_payloads()
    {
        var m = new TranscriptModel();
        m.Append(["""{"type":"user","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"/9j/"}},{"type":"image","source":{"type":"url","data":"secret"}},{"type":"image","source":false},{"type":"audio","data":"secret"}]}}"""]);
        var user = Assert.IsType<UserMessageItem>(Assert.Single(m.Items));
        Assert.Equal(["/9j/"], user.Images);
        Assert.Null(user.MovedImages);
        Assert.Contains("Unsupported image", user.Text);
        Assert.Contains("Unsupported media", user.Text);
        Assert.DoesNotContain("secret", user.Text);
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
    }
}
