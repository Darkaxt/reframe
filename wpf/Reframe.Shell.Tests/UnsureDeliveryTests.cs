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
        // The prompt took it, or still holds it.
        Assert.Equal(UnsureDelivery.Verdict.Arrived, Report.On(Prompt(""), [], Now.AddMinutes(1)));
        Assert.Equal(UnsureDelivery.Verdict.NotSent, Report.On(Prompt("[Reframe: go on.] And report."), [], Now.AddMinutes(1)));
        Assert.Contains("\"Worker\"", UnsureDelivery.NotKnown("Worker"));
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
    }

    /// <summary>Reframe stops between the paste and its Enter: an empty prompt then says that it never arrived.</summary>
    [Fact]
    public void It_is_kept_over_a_restart_as_what_it_was()
    {
        var file = Path.Combine(Path.GetTempPath(), $"unsure-{Guid.NewGuid():N}", "held.json");
        try
        {
            var message = new HeldMessage("a", "Worker", "b", "Opener", "Go on.", Now.ToUnixTimeMilliseconds());
            HeldMessages.Save(file, [message.With(Report), message.With(Report with { Entered = false }), message.With(Report).With(null)]);
            var held = HeldMessages.Load(file);
            Assert.Equal(Report, held[0].Unsure());
            Assert.Equal(UnsureDelivery.Verdict.NotSent, held[1].Unsure()!.On(Prompt(""), [], Now.AddMinutes(1)));
            Assert.Equal(UnsureDelivery.Verdict.Arrived, held[1].Unsure()!.On(Prompt(""), [(Report.Text.Text, Now)], Now.AddMinutes(1)));
            Assert.Null(held[2].Unsure());
            Assert.Equal(message, held[2]);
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
    }
}
