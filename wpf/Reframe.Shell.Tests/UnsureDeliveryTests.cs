using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>What becomes of messages whose outcome is not known at once: after an Enter, a refusal, or something the user sent.</summary>
public class UnsureDeliveryTests
{
    static readonly DateTimeOffset Now = new(2026, 12, 29, 4, 14, 0, TimeSpan.Zero);
    static readonly UnsureDelivery Report = new(new SentText("[Reframe: go on.]\n\nAnd report."), Now, 7);

    static ClientScreen.Look Prompt(string text) => new(Standing.Prompt, text);

    [Fact]
    public void A_message_is_neither_delivered_nor_typed_again_before_something_tells()
    {
        // The screen is not readable, or a question covers the prompt (#929).
        Assert.Equal(UnsureDelivery.Verdict.Wait, Report.On(null, [], Now.AddMinutes(1)));
        Assert.Equal(UnsureDelivery.Verdict.Wait, Report.On(new(Standing.Other, ""), [], Now.AddMinutes(1)));
        Assert.Equal(UnsureDelivery.Verdict.Wait, Report.On(Prompt("Another draft"), [("Another message", Now.AddSeconds(3))], Now.AddMinutes(1)));
        Assert.Equal(UnsureDelivery.Verdict.Unknown, Report.On(null, [], Now + UnsureDelivery.GivesUp));
        // The Enter was lost behind a menu, which the user closed, and then cleared the prompt: empty tells nothing.
        Assert.Equal(UnsureDelivery.Verdict.Wait, Report.On(Prompt(""), [], Now.AddMinutes(1)));
        Assert.Equal(UnsureDelivery.Verdict.NotSent, Report.On(Prompt("[Reframe: go on.] And report."), [], Now.AddMinutes(1)));
        // It still stands there, and could not be taken out all the time: that ends too, and so does an empty prompt.
        Assert.Equal(UnsureDelivery.Verdict.Unknown, Report.On(Prompt("[Reframe: go on.] And report."), [], Now + UnsureDelivery.GivesUp));
        Assert.Equal(UnsureDelivery.Verdict.Unknown, Report.On(Prompt(""), [], Now + UnsureDelivery.GivesUp));
        Assert.Equal(UnsureDelivery.Verdict.Arrived, Report.On(null, [(Report.Text.Text, Now)], Now + UnsureDelivery.GivesUp));
        Assert.Contains("\"Worker\"", UnsureDelivery.NotKnown("Worker"));
    }

    /// <summary>What stands there is Reframe's only by its record, however much it looks like it (#927).</summary>
    [Fact]
    public void The_record_ends_with_a_key_another_process_or_a_prompt_seen_without_it()
    {
        var there = Prompt("[Reframe: go on.] And report.");
        Assert.Equal(Report, Report.After(there, 7, Now.AddSeconds(-1)));
        Assert.Equal(Report, Report.After(there, 7, null));
        // A screen that shows no prompt says nothing of it.
        Assert.Equal(Report, Report.After(null, 7, null));
        Assert.Equal(Report, Report.After(new(Standing.LimitMenu, ""), 7, null));
        foreach (var ended in new[] { Report.After(there, 7, Now.AddSeconds(1)), Report.After(there, 8, null), Report.After(there, 0, null), Report.After(Prompt(""), 7, null),
            Report.After(Prompt("Another draft"), 7, null) })
        {
            Assert.False(ended.Own);
            Assert.False(ended.StillOwn(7, null));
            // The same text, or a mark for it, that comes to stand there afterwards.
            Assert.Equal(UnsureDelivery.Verdict.Wait, ended.On(there, [], Now.AddMinutes(1)));
            Assert.Equal(UnsureDelivery.Verdict.Wait, ended.On(Prompt("[Pasted text #3 +2 lines]"), [], Now.AddMinutes(1)));
        }
    }

    [Fact]
    public void The_conversation_tells_that_it_arrived_but_not_with_an_older_message()
    {
        var model = new TranscriptModel();
        model.Append(["{\"type\":\"user\",\"uuid\":\"u1\",\"timestamp\":\"2026-12-29T04:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"[Reframe: go on.]\\n\\nAnd report.\"}}"]);
        Assert.Equal(UnsureDelivery.Verdict.Wait, Report.On(null, UnsureDelivery.SaidIn(model), Now.AddMinutes(1)));
        model.Append(["{\"type\":\"user\",\"uuid\":\"u2\",\"timestamp\":\"2026-12-29T04:14:01Z\",\"message\":{\"role\":\"user\",\"content\":\"[Reframe: go on.]\\n\\nAnd report.\"}}"]);
        Assert.Equal(UnsureDelivery.Verdict.Arrived, Report.On(null, UnsureDelivery.SaidIn(model), Now.AddMinutes(1)));
        Assert.True(Report.Text.IsIn("[Reframe: go on.]\r\n\r\nAnd report."));
        Assert.False(Report.Text.IsIn("[Reframe: go on.]"));
        Assert.False(Report.Text.IsIn(null));
        // Images without words: just so many.
        var images = new SentText("", 2);
        Assert.True(images.IsIn("[Image #3] [Image #4]"));
        Assert.True(images.IsIn("[Image #3]\n[Image #4]\n[image]\n[image]"));
        Assert.False(images.IsIn("[Image #3]"));
        Assert.False(images.IsIn("[Image #3] [Image #4] What is this?"));
        Assert.False(images.IsIn("Go on."));
    }

    /// <summary>What a client tells is this text only by whole lines (#929). The forms are Claude Code's own: a paste in tags, and queued messages joined.</summary>
    [Theory]
    [InlineData("Go", 0, "Go", true)]
    [InlineData("Go", 0, "Do not Go yet", false)]
    [InlineData("Go", 0, "Go yet", false)]
    [InlineData("Go", 0, "\n\n<pasted_content id=\"a1\">\nGo\n</pasted_content id=\"a1\">\n", true)]
    [InlineData("Go", 0, "\n\n<pasted_content id=\"a1\">\nDo not Go yet\n</pasted_content id=\"a1\">\n", false)]
    [InlineData("Go", 0, "Not <pasted_content id=\"a1\">\nyet\n</pasted_content id=\"a1\">Go", true)]
    [InlineData("Go", 0, "First.\n\nGo\n\nLast.", true)]
    [InlineData("One.\n\n  Two.", 0, "Before.\r\nOne.\r\n Two. \r\nAfter.", true)]
    [InlineData("One.\nTwo.", 0, "One.\nBetween.\nTwo.", false)]
    [InlineData("One.\nTwo.", 0, "One.\nTwo. And more.", false)]
    [InlineData("See:\n<pasted_content id=\"b\">\nx\n</pasted_content id=\"b\">", 0, "See:\n<pasted_content id=\"b\">\nx\n</pasted_content id=\"b\">", true)]
    [InlineData("What is this?", 1, "[Image #3] What is this?\n[image]", true)]
    [InlineData("What is this?", 1, "What is this?", false)]
    [InlineData("What is this?", 1, "[Image #3] Not that. What is this?\n[image]", false)]
    [InlineData("Both.", 2, "[Image #3][Image #4] Both.\n[image]\n[image]", true)]
    [InlineData("Both.", 2, "[Image #3] Both.\n[image]", false)]
    [InlineData("Go", 0, "[Image #3] Go\n[image]", false)]
    public void Only_whole_lines_tell_that_a_text_arrived(string text, int images, string told, bool arrived)
    {
        var sent = new UnsureDelivery(new SentText(text, images), Now, 7);
        // By the submit event, and by the conversation.
        Assert.Equal(arrived, sent.Text.IsIn(told));
        Assert.Equal(arrived, sent.ArrivedIn([(told, Now.AddSeconds(1))]));
        Assert.False(sent.ArrivedIn([(told, Now.AddMinutes(-1))]));
    }

    /// <summary>A prompt taller than the screen: its shown rows can be another text's; without any, or with images, they tell nothing.</summary>
    [Fact]
    public void A_cropped_prompt_ends_the_record_only_with_the_rows_of_another_text()
    {
        Assert.Equal(Report, Report.Seen(new(Standing.Cropped, "")));
        Assert.Equal(Report, Report.Seen(new(Standing.Cropped, "And report.", 100)));
        Assert.False(Report.Seen(new(Standing.Cropped, "And something else.", 100)).Own);
        var images = Report with { Text = new SentText("And report.", 1) };
        Assert.Equal(images, images.Seen(new(Standing.Cropped, "report.", 100)));
    }

    /// <summary>Reframe stops between the paste and its Enter: nothing is typed again only because it starts.</summary>
    [Fact]
    public void It_is_kept_over_a_restart_as_what_it_was()
    {
        var file = Path.Combine(Path.GetTempPath(), $"unsure-{Guid.NewGuid():N}", "held.json");
        try
        {
            var message = new HeldMessage("a", "Worker", "b", "Opener", "Go on.", Now.ToUnixTimeMilliseconds());
            HeldMessages.Save(file, [message.With(Report), message.With(Report with { Entered = false }), message.With(Report).With(null), message.With(Report with { Own = false }), message.With(Report with { Begun = true })]);
            var held = HeldMessages.Load(file);
            Assert.Equal(Report, held[0].Unsure());
            Assert.Equal(UnsureDelivery.Verdict.NotEntered, held[1].Unsure()!.On(Prompt(""), [], Now.AddMinutes(1)));
            Assert.Equal(UnsureDelivery.Verdict.Arrived, held[1].Unsure()!.On(Prompt(""), [(Report.Text.Text, Now)], Now.AddMinutes(1)));
            Assert.Null(held[2].Unsure());
            Assert.Equal(message, held[2]);
            Assert.False(held[3].Unsure()!.Own);
            // A removal that was begun goes on after the restart; without that a beginning is nobody's.
            Assert.Equal(UnsureDelivery.Verdict.NotSent, held[4].Unsure()!.On(Prompt("[Reframe: go on.]"), [], Now.AddMinutes(1)));
            Assert.Equal(UnsureDelivery.Verdict.Wait, held[0].Unsure()!.On(Prompt("[Reframe: go on.]"), [], Now.AddMinutes(1)));
            // A file from before the record: it is looked for, and nothing is taken out for it.
            File.WriteAllText(file, """[{"TargetId":"a","TargetName":"Worker","AskerId":"","AskerName":"","Text":"Go on.","HeldAt":3,"UnsureSince":3,"UnsureClient":7}]""");
            var old = Assert.Single(HeldMessages.Load(file));
            Assert.False(old.Unsure()!.Own);
            Assert.False(old.Theirs);
            Assert.Null(old.Run);
        }
        finally
        {
            Directory.Delete(Path.GetDirectoryName(file)!, true);
        }
    }

    /// <summary>Reframe stops between the paste and its Enter, and starts again: the prompt is empty, or shows it still, after a minute or after hours
    /// (#1024). It is one message that waits, and goes in once.</summary>
    [Theory]
    [InlineData("", 1)]
    [InlineData("", 180)]
    [InlineData("Go on.", 1)]
    [InlineData("Go on.", 180)]
    [InlineData(null, 180)]
    public void Without_an_Enter_it_is_a_message_that_waits(string? shown, int minutes)
    {
        var message = new HeldMessage("a", "Worker", "b", "Opener", "Go on.", Now.ToUnixTimeMilliseconds());
        var run = PendingRun.Of(message.With(new UnsureDelivery(new SentText("Go on."), Now, 7, Entered: false)), resume: false, [], Now.AddMinutes(minutes));
        ClientScreen.Look? look = shown is null ? null : Prompt(shown);
        Assert.Equal(UnsureDelivery.Verdict.NotEntered, run.Unsure!.On(look, [], Now.AddMinutes(minutes)));
        // The user pressed Enter on it.
        Assert.Equal(UnsureDelivery.Verdict.Arrived, run.Unsure.On(look, [("Go on.", Now.AddMinutes(1))], Now.AddMinutes(minutes)));
        run.WaitsAgain();
        Assert.Equal((PendingRun.Stop.Message, "Go on."), (run.AtStop, run.Text));
        // An Enter leaves it as it was: only looked for.
        Assert.Equal(minutes < 10 ? UnsureDelivery.Verdict.Wait : UnsureDelivery.Verdict.Unknown, new UnsureDelivery(new SentText("Go on."), Now, 7).On(Prompt(""), [], Now.AddMinutes(minutes)));
    }

    /// <summary>What a text without an Enter left in the prompt is kept beside the messages and never becomes one (#1024).</summary>
    [Fact]
    public void What_is_left_in_a_prompt_is_kept_beside_the_messages()
    {
        var file = Path.Combine(Path.GetTempPath(), $"left-{Guid.NewGuid():N}", "held.json");
        try
        {
            var message = new HeldMessage("a", "Worker", "b", "Opener", "Go on.", Now.ToUnixTimeMilliseconds());
            var left = new UnsureDelivery(new SentText("Go on."), Now, 7, Entered: false);
            HeldMessages.Save(file, [message, HeldMessages.CleanUpOf("a", left, Now.AddMinutes(1)), HeldMessages.CleanUpOf("b", left with { Begun = true }, Now)]);
            var held = HeldMessages.Load(file);
            var clean = HeldMessages.TakeCleanUps(held);
            Assert.Equal(message, Assert.Single(held));
            Assert.Null(held[0].Unsure());
            Assert.Equal((2, left, left with { Begun = true }), (clean.Count, clean["a"], clean["b"]));
            Assert.Empty(HeldMessages.TakeCleanUps(held));
        }
        finally
        {
            Directory.Delete(Path.GetDirectoryName(file)!, true);
        }
    }

    /// <summary>The Stop of a refused turn comes before the typing has returned (#930).</summary>
    [Fact]
    public async Task A_refused_brief_has_the_thread_go_on_and_a_refused_starting_turn_has_not()
    {
        var starting = new FirstBrief("The task") { Started = true };
        Assert.False(await starting.NeedsGoOnAsync());
        // Refused itself: the word to go on waits, and only that.
        var brief = new FirstBrief("The task") { Started = true, Giving = true };
        var needs = brief.NeedsGoOnAsync();
        Assert.False(needs.IsCompleted);
        brief.Ended(sent: true);
        Assert.True(await needs);
        // The refusal was the starting turn's, told late: the brief waits in the queue, and only that.
        var held = new FirstBrief("The task") { Started = true, Giving = true };
        needs = held.NeedsGoOnAsync();
        held.Ended(sent: false);
        Assert.False(await needs);
        Assert.False(await new FirstBrief(null) { Started = true }.NeedsGoOnAsync());
    }

    [Fact]
    public void Only_what_the_user_sent_makes_the_old_task_obsolete()
    {
        var turns = new UserTurns();
        // Writing a draft tells nothing here; an Enter only with the turn that follows (#940).
        Assert.False(turns.Worked("a", Now));
        turns.Entered("a", Now);
        Assert.Equal(0, turns.Count("a"));
        Assert.True(turns.Worked("a", Now.AddSeconds(2)));
        Assert.Equal(1, turns.Count("a"));
        // One Enter, one turn; a late turn is another's.
        Assert.False(turns.Worked("a", Now.AddSeconds(3)));
        turns.Entered("a", Now);
        Assert.False(turns.Worked("a", Now.AddMinutes(1)));
        // Reframe's own message starts the next turn.
        turns.Entered("a", Now);
        turns.NotTheirs("a");
        Assert.False(turns.Worked("a", Now.AddSeconds(1)));
        // The client tells which prompt it took.
        Assert.True(turns.Submitted("a", "Do this instead.", null, Now));
        Assert.False(turns.Submitted("a", GeminiTurnErrors.GoOn, null, Now));
        Assert.False(turns.Submitted("a", null, null, Now));
        Assert.Equal(2, turns.Count("a"));
        // Found out late: news only when no turn has told of it since, and no new turn (#940).
        Assert.False(turns.Arrived("a", Now.AddMinutes(-1)));
        Assert.True(turns.Arrived("a", Now.AddMinutes(1)));
        Assert.False(turns.Arrived("a", Now.AddMinutes(1)));
        Assert.True(turns.Arrived("b", Now));
        Assert.Equal((2, 0), (turns.Count("a"), turns.Count("b")));
    }
}
