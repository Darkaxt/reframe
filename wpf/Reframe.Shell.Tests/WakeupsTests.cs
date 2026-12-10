using System.Text.Json.Nodes;
using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A wake-up a thread scheduled for itself, read from its transcript (Wakeups).</summary>
public class WakeupsTests
{
    static readonly DateTimeOffset At = new(2026, 12, 5, 17, 0, 0, TimeSpan.Zero);

    static string Call(string id, DateTimeOffset at, JsonObject input) => new JsonObject
    {
        ["type"] = "assistant", ["timestamp"] = at.ToString("O"),
        ["message"] = new JsonObject { ["content"] = new JsonArray(new JsonObject { ["type"] = "tool_use", ["id"] = id, ["name"] = "ScheduleWakeup", ["input"] = input }) },
    }.ToJsonString();

    static string Result(string id, bool error) => new JsonObject
    {
        ["type"] = "user",
        ["message"] = new JsonObject { ["content"] = new JsonArray(new JsonObject { ["type"] = "tool_result", ["tool_use_id"] = id, ["is_error"] = error, ["content"] = "Next wakeup scheduled" }) },
    }.ToJsonString();

    [Fact]
    public void The_last_accepted_call_says_when_the_thread_wakes()
    {
        var lines = new[]
        {
            Call("a", At, new JsonObject { ["delaySeconds"] = 600, ["reason"] = "old" }),
            Result("a", false),
            "not json",
            Call("b", At.AddMinutes(1), new JsonObject { ["delaySeconds"] = 1200, ["reason"] = "Retry the cleanup" }),
            Result("b", false),
        };
        var wake = Wakeups.Pending(lines, At.AddMinutes(2));
        Assert.Equal(At.AddMinutes(21), wake!.At);
        Assert.Equal("Retry the cleanup", wake.Reason);
        // Past its time: nothing pending.
        Assert.Null(Wakeups.Pending(lines, At.AddMinutes(22)));
    }

    [Fact]
    public void A_stop_or_a_refused_call_leaves_nothing_pending()
    {
        var stopped = new[]
        {
            Call("a", At, new JsonObject { ["delaySeconds"] = 600 }), Result("a", false),
            Call("b", At, new JsonObject { ["stop"] = true }), Result("b", false),
        };
        Assert.Null(Wakeups.Pending(stopped, At));
        var refused = new[]
        {
            Call("a", At, new JsonObject { ["delaySeconds"] = 600 }), Result("a", false),
            Call("b", At, new JsonObject { ["delaySeconds"] = 30 }), Result("b", true),
        };
        Assert.Equal(At.AddMinutes(10), Wakeups.Pending(refused, At)!.At);
    }

    [Fact]
    public void The_transcript_tail_is_read()
    {
        var file = Path.Combine(Path.GetTempPath(), $"wakeups-{Guid.NewGuid():N}.jsonl");
        try
        {
            var now = DateTimeOffset.UtcNow;
            var filler = string.Concat(Enumerable.Repeat(new string('x', 1000) + "\n", Wakeups.TailBytes / 1000 + 10));
            File.WriteAllText(file, filler + Call("a", now, new JsonObject { ["delaySeconds"] = 300 }) + "\n" + Result("a", false) + "\n");
            Assert.Equal(now.AddMinutes(5), Wakeups.FromTranscript(file, now)!.At);
            Assert.Null(Wakeups.FromTranscript(file + ".missing", now));
        }
        finally
        {
            File.Delete(file);
        }
    }

    [Fact]
    public void Its_text_names_the_time_and_why()
    {
        var now = DateTimeOffset.Now;
        var wake = new Wakeup(now, " Retry ");
        Assert.Equal($"Wakes at {wake.At.ToLocalTime():HH:mm} · Retry", Wakeups.Text(wake, now));
        Assert.StartsWith("Wakes at ", Wakeups.Text(new Wakeup(now.AddDays(2), null), now));
    }

    [Fact]
    public void A_carried_wake_up_keeps_its_prompt()
    {
        var lines = new[] { Call("a", At, new JsonObject { ["delaySeconds"] = 600, ["reason"] = "CI", ["prompt"] = "/loop check CI" }), Result("a", false) };
        var wake = Wakeups.Pending(lines, At)!;
        Assert.Equal("/loop check CI", wake.Prompt);
        // A slash command goes in as it is; a plain prompt under a line saying why; the /loop sentinel as "go on".
        Assert.Equal("/loop check CI", Wakeups.CarriedPrompt(wake));
        var plain = Wakeups.CarriedPrompt(wake with { Prompt = "Check the build." });
        Assert.StartsWith("[Reframe: the wake-up you scheduled (CI).", plain);
        Assert.EndsWith("\nCheck the build.", plain);
        Assert.EndsWith("\nContinue the loop or task this wake-up was for.", Wakeups.CarriedPrompt(wake with { Prompt = "<<autonomous-loop-dynamic>>" }));
    }

    [Fact]
    public void The_last_entry_time_is_read_from_the_tail()
    {
        var file = Path.GetTempFileName();
        try
        {
            File.WriteAllText(file, Call("a", At, new JsonObject { ["delaySeconds"] = 60 }) + "\n" + Call("b", At.AddMinutes(3), new JsonObject { ["delaySeconds"] = 60 }) + "\n");
            Assert.Equal(At.AddMinutes(3), Wakeups.LastEntryAt(file));
        }
        finally
        {
            File.Delete(file);
        }
    }
}
