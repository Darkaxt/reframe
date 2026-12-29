using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>The images of a message not sent yet: they belong to it wherever it goes.</summary>
public sealed class ChatDraftImagesTests : IDisposable
{
    const string One = "C:\\x\\one.png", Two = "C:\\x\\two.png";
    readonly string folder = Path.Combine(Path.GetTempPath(), "reframe-drafts-" + Guid.NewGuid().ToString("N"));
    DateTimeOffset now = new(2026, 12, 1, 8, 0, 0, 200, TimeSpan.Zero);

    readonly List<ChatDrafts> made = [];

    public void Dispose()
    {
        foreach (var drafts in made) Assert.True(drafts.Written().Wait(TimeSpan.FromSeconds(10)));
        if (Directory.Exists(folder)) Directory.Delete(folder, true);
    }

    ChatDrafts New()
    {
        made.Add(new(folder, () => now));
        return made[^1];
    }

    ChatDrafts Restarted(ChatDrafts drafts)
    {
        Assert.True(drafts.Flush(TimeSpan.FromSeconds(10)));
        var again = New();
        again.Load(_ => true);
        return again;
    }

    ChatDrafts.Record Shown(string key, string text, int pictures) => new(key, now, text, pictures);

    [Fact]
    public void They_keep_their_order_and_outlive_a_restart()
    {
        var drafts = New();
        var wrote = 0;
        drafts.Wrote += _ => wrote++;
        drafts.Attach("a", [Two, One]);
        drafts.Attach("a", [Two]);
        Assert.Equal([Two, One], drafts.Of("a").Images);
        Assert.True(drafts.Marked("a") && drafts.Holds("a"));
        Assert.Equal(1, wrote);
        drafts = Restarted(drafts);
        Assert.Equal([Two, One], drafts.Of("a").Images);
        Assert.All([One, Two], f => Assert.Contains(Path.GetFileName(f), drafts.Everything()));
        drafts.Detach("a", Two);
        Assert.Equal([One], drafts.Of("a").Images);
        drafts.Detach("a", One);
        Assert.False(drafts.Holds("a"));
    }

    [Fact]
    public void Duplicate_image_paths_are_kept_and_removed_by_occurrence()
    {
        var drafts = New();
        drafts.Edit("a", "hi", 2);
        drafts.Of("a").Show([One, One]);
        Assert.Equal([One, One], drafts.Of("a").Images);
        drafts.DetachAt("a", 0);
        Assert.Equal([One], drafts.Of("a").Images);
        drafts.DetachAt("a", 0);
        Assert.Empty(drafts.Of("a").Images);
    }

    [Fact]
    public void A_draft_from_before_has_its_paths_in_the_text()
    {
        Directory.CreateDirectory(folder);
        File.WriteAllText(Path.Combine(folder, "a.json"), """{"Text":"see C:\\x\\one.png","Caret":3,"Files":["C:\\x\\one.png"],"Revision":4,"Edits":4,"Waiting":[{"Id":"w","Text":"sent","Conversation":"c","State":2,"From":""}],"Claimed":[]}""");
        var drafts = New();
        Assert.Empty(drafts.Load(_ => true));
        Assert.Equal(("see " + One, 0, 1), (drafts.Of("a").Text, drafts.Of("a").Images.Count, drafts.Of("a").Waiting.Count));
    }

    [Theory]
    [InlineData("What is this?", "[Image #7][Image #8] What is this?")]
    [InlineData("What is this?", "[Image #7] [Image #8]\nWhat is this?")]
    [InlineData("What is this?", "[Image #7] [Image #8] \n\n<pasted_content id=\"ab\">\nWhat is this?\n</pasted_content id=\"ab\">")]
    [InlineData("", "[Image #7][Image #8]")]
    public void The_record_of_a_message_with_images_confirms_it(string text, string recorded)
    {
        var drafts = New();
        drafts.Attach("a", [One, Two]);
        drafts.Edit("a", text, 0);
        var (id, _) = drafts.Begin("a", "c", text, [One, Two]);
        drafts.Dispatch("a", id, "c");
        // The text alone, or with fewer images, is another message.
        Assert.False(drafts.Seen("a", "c", [Shown("k0", text + "x", 2), Shown("k1", "[Image #6] " + text, 1)]));
        drafts.End("a", id, SendOutcome.Written);
        Assert.Empty(drafts.Of("a").Images);
        Assert.True(drafts.Seen("a", "c", [Shown("k2", recorded, 2)]));
        Assert.Empty(drafts.Of("a").Waiting);
    }

    [Fact]
    public void Images_sent_as_paths_are_recognized_too()
    {
        var drafts = New();
        var (id, _) = drafts.Begin("a", "c", "Look.", [One], One + " Look.");
        drafts.Dispatch("a", id, "c");
        drafts.End("a", id, SendOutcome.Written);
        Assert.True(drafts.Seen("a", "c", [Shown("k", One + " Look.", 0)]));
    }

    [Fact]
    public void A_failed_send_keeps_the_box_and_what_was_attached_since_stays()
    {
        var drafts = New();
        drafts.Attach("a", [One]);
        drafts.End("a", drafts.Begin("a", "c", "", [One]).Id, SendOutcome.NotWritten, "no");
        Assert.Equal([One], drafts.Of("a").Images);
        // Sent again, while another image is added: only what was sent leaves.
        var again = drafts.Begin("a", "c", "", [One]).Id;
        Assert.Single(drafts.Of("a").Waiting);
        drafts.Attach("a", [Two]);
        drafts.End("a", again, SendOutcome.Written);
        Assert.Equal([One, Two], drafts.Of("a").Images);
    }

    [Fact]
    public void A_message_that_did_not_arrive_comes_back_with_its_images()
    {
        var drafts = New();
        drafts.Edit("a", "Look.", 5);
        drafts.Attach("a", [One]);
        var id = drafts.Begin("a", "c", "Look.", [One]).Id;
        drafts.End("a", id, SendOutcome.Uncertain, "broke");
        Assert.True(drafts.Of("a").Text == "" && drafts.Of("a").Images.Count == 0);
        Assert.Contains(Path.GetFileName(One), drafts.Everything());
        drafts.Edit("a", "Something else", 0);
        drafts = Restarted(drafts);
        drafts.Settle("a", id, putBack: true);
        Assert.Equal(("Look.", One), (drafts.Of("a").Text, Assert.Single(drafts.Of("a").Images)));
        drafts.Down("a", []);
        Assert.Equal(("Something else", 0), (drafts.Of("a").Text, drafts.Of("a").Images.Count));
    }

    [Fact]
    public void Up_brings_a_sent_message_with_its_images_and_Down_what_was_there()
    {
        var drafts = New();
        var loaded = 0;
        SentMessage[] sent = [new("k0", "older"), new("k1", "newer") { Load = () => { loaded++; return [One]; } }];
        drafts.Edit("a", "mine", 4);
        drafts.Attach("a", [Two]);
        Assert.Equal(0, loaded);
        drafts.Up("a", sent, "c");
        Assert.Equal(("newer", One), (drafts.Of("a").Text, Assert.Single(drafts.Of("a").Images)));
        // Another image is a change of it, which stays.
        drafts.Detach("a", One);
        drafts = Restarted(drafts);
        drafts.Up("a", sent, "c");
        Assert.Equal(("older", 0), (drafts.Of("a").Text, drafts.Of("a").Images.Count));
        drafts.Down("a", sent, "c");
        Assert.Equal(("newer", 0), (drafts.Of("a").Text, drafts.Of("a").Images.Count));
        drafts.Down("a", sent, "c");
        Assert.Equal(("mine", Two), (drafts.Of("a").Text, Assert.Single(drafts.Of("a").Images)));
    }

    [Fact]
    public void A_fork_puts_text_and_images_in_the_new_threads_box()
    {
        var drafts = New();
        drafts.Put("fork", "", mine: true, images: [One]);
        Assert.Equal([One], drafts.Of("fork").Images);
        Assert.True(Restarted(drafts).Marked("fork"));
    }

    [Fact]
    public void Literal_image_placeholder_survives_record_recall_display_and_fork()
    {
        var ts = now.ToString("O");
        // 1. Single literal "[image]" without any picture.
        var literalLine = $$$"""{"type":"user","uuid":"u1","timestamp":"{{{ts}}}","message":{"role":"user","content":"[image]"}}""";
        var model = new TranscriptModel();
        model.Append([literalLine]);
        var u1 = Assert.IsType<UserMessageItem>(Assert.Single(model.Items));
        Assert.Equal("[image]", u1.UserText);
        Assert.Empty(u1.Images);
        Assert.True(TranscriptIndex.IsMine(u1));
        Assert.Equal("[image]", TranscriptIndex.Snippet(u1));
        Assert.Equal("[image]", ImageMarks.StripMarks(u1.UserText, u1.Images.Count));

        var drafts = New();
        var (id1, _) = drafts.Begin("a", "c", "[image]", []);
        drafts.Dispatch("a", id1, "c");
        drafts.End("a", id1, SendOutcome.Written);
        var records1 = ChatDrafts.RecordsOf(model.Items);
        Assert.Single(records1);
        Assert.True(drafts.Seen("a", "c", records1));
        Assert.Equal(("[image]", 0), (TranscriptFork.Again(System.Text.Encoding.UTF8.GetBytes(literalLine), _ => null).Text,
            TranscriptFork.Again(System.Text.Encoding.UTF8.GetBytes(literalLine), _ => null).Images.Count));

        // 2. One actual picture plus a literal "[image]" line.
        var withPicLine = $$$"""{"type":"user","uuid":"u2","timestamp":"{{{ts}}}","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0K"}},{"type":"text","text":"[Image #1]\n[image]"}]}}""";
        var model2 = new TranscriptModel();
        model2.Append([withPicLine]);
        var u2 = Assert.IsType<UserMessageItem>(Assert.Single(model2.Items));
        Assert.Equal("[Image #1]\n[image]", u2.UserText);
        Assert.Single(u2.Images);
        Assert.Equal("[image]", ImageMarks.StripMarks(u2.UserText, u2.Images.Count));

        var (id2, _) = drafts.Begin("a", "c", "[image]", [One]);
        drafts.Dispatch("a", id2, "c");
        drafts.End("a", id2, SendOutcome.Written);
        var records2 = ChatDrafts.RecordsOf(model2.Items);
        Assert.Single(records2);
        Assert.True(drafts.Seen("a", "c", records2));
        var forked = TranscriptFork.Again(System.Text.Encoding.UTF8.GetBytes(withPicLine), _ => One);
        Assert.Equal(("[image]", One), (forked.Text, Assert.Single(forked.Images)));
    }
}
