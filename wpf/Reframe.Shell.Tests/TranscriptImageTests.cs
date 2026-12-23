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
        Assert.EndsWith("\n[Unsupported media]", user.Text);
        Assert.DoesNotContain("secret", user.Text);
    }

    [Fact]
    public void Read_images_do_not_create_user_turns_even_before_the_result()
    {
        var m = new TranscriptModel();
        m.Append([
            """{"type":"assistant","message":{"content":[{"type":"tool_use","id":"r","name":"Read","input":{}}]}}""",
            """{"type":"user","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},{"type":"tool_result","tool_use_id":"r","content":"attached"}]}}"""
        ]);
        var group = Assert.IsType<ToolGroupItem>(Assert.Single(m.Items));
        Assert.Equal("attached", Assert.Single(group.Calls).Result);
    }

    [Fact]
    public void Attachment_limits_apply_to_the_whole_draft_and_text_wins_on_paste()
    {
        Assert.False(AgentAttachments.ShouldPasteImage(true, true));
        Assert.True(AgentAttachments.ShouldPasteImage(false, true));
        var draft = new AgentAttachments();
        var gif = "GIF89a"u8.ToArray();
        Assert.Throws<InvalidDataException>(() => draft.Add(gif, "gemini"));
        Assert.Empty(draft.ToArray());
        draft.Add(gif, "chatgpt");
        draft.Remove(gif);
        byte[] jpeg = [255, 216, 255];
        var full = new byte[2 * 1024 * 1024];
        jpeg.CopyTo(full, 0);
        draft.Add(full);
        Assert.Throws<InvalidDataException>(() => draft.Add(jpeg));
        draft.Remove(full);
        Assert.Throws<InvalidDataException>(() => draft.Add([1, 2, 3]));
        for (int i = 0; i < 20; i++) draft.Add(jpeg);
        Assert.Throws<InvalidDataException>(() => draft.Add(jpeg));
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
