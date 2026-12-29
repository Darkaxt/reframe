using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class GeminiTurnErrorsTests
{
    [Fact]
    public void The_first_error_retries_the_second_in_a_row_reports_and_a_clean_stop_starts_over()
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", null, Now));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("a", "NOT_FOUND (code 404)", Now));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("b", "NOT_FOUND (code 404)", Now));
        Assert.Equal(GeminiTurnErrors.Action.Report, errors.Stopped("a", "NOT_FOUND (code 404)", Now));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", "NOT_FOUND (code 404)", Now));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", "", Now));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("a", "UNAVAILABLE", Now));
        Assert.Contains("\"touch\"", GeminiTurnErrors.Report("touch", "UNAVAILABLE"));
        Assert.Contains("404", GeminiTurnErrors.Retry("404"));
    }

    static readonly DateTimeOffset Now = new(2026, 12, 29, 4, 14, 0, TimeSpan.Zero);

    static string Refused(string reset) => $"generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits.{reset}";

    [Theory]
    [InlineData(" Resets in 34m42s.", 34 * 60 + 42)]
    [InlineData(" Resets in 4h0m12s.", 4 * 3600 + 12)]
    [InlineData(" Resets in 2d3h.", 51 * 3600)]
    [InlineData(" Resets in 9s.", 9)]
    [InlineData(" Resets in 12.5s.", 12)]
    public void A_refusal_for_the_limit_waits_for_the_reset_and_is_told_once(string reset, int seconds)
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.Wait, errors.Stopped("a", Refused(reset), Now));
        var until = Now.AddSeconds(seconds + 60);
        Assert.Equal(until, errors.LimitedUntil("a", Now));
        Assert.Null(errors.LimitedUntil("b", Now));
        // Refused again for the same reset: known.
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", Refused(reset), Now.AddSeconds(2)));
        // The reset passed; the next one is another.
        Assert.Null(errors.LimitedUntil("a", until.AddSeconds(3)));
        Assert.Equal(GeminiTurnErrors.Action.Wait, errors.Stopped("a", Refused(" Resets in 5h."), until.AddMinutes(1)));
    }

    [Fact]
    public void A_refusal_without_a_time_is_reported_once_and_not_retried()
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.NoTime, errors.Stopped("a", Refused(""), Now));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", Refused(""), Now));
        Assert.Null(errors.LimitedUntil("a", Now));
        // Another error that names no limit goes on at once, as before.
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("b", "RESOURCE_EXHAUSTED: the model is overloaded", Now));
    }

    [Fact]
    public void A_turn_that_ends_well_ends_the_limit_and_a_restart_does_not()
    {
        var errors = new GeminiTurnErrors();
        errors.Stopped("a", Refused(" Resets in 1h."), Now);
        var until = errors.LimitedUntil("a", Now)!.Value;
        var again = new GeminiTurnErrors();
        again.Restore("a", until);
        Assert.Equal(until, again.LimitedUntil("a", Now));
        Assert.Equal(GeminiTurnErrors.Action.None, again.Stopped("a", Refused(" Resets in 59m."), Now.AddMinutes(1)));
        Assert.Equal(GeminiTurnErrors.Action.None, again.Stopped("a", null, Now.AddMinutes(5)));
        Assert.Null(again.LimitedUntil("a", Now));
    }

    /// <summary>What the window does with it, without the window: kept in the file at a stop, back at the next start.</summary>
    [Fact]
    public void A_refused_thread_goes_on_after_the_reset_also_over_a_restart_and_its_opener_is_told_once()
    {
        var file = Path.Combine(Path.GetTempPath(), $"limit-{Guid.NewGuid():N}", "held.json");
        try
        {
            var errors = new GeminiTurnErrors();
            // Wait is what has the opener told; a second one would tell it again.
            Assert.Equal(GeminiTurnErrors.Action.Wait, errors.Stopped("a", Refused(" Resets in 1h."), Now));
            errors.Looked("a", Now);
            var goOn = errors.GoOnLater("a", "Worker", Now)!;
            Assert.Null(errors.GoOnLater("b", "Other", Now));
            HeldMessages.Save(file, [errors.Keep(goOn, Now.AddMinutes(1)), errors.Keep(goOn with { TargetId = "b" }, Now)]);

            var again = new GeminiTurnErrors();
            var held = HeldMessages.Load(file);
            held.ForEach(again.Restore);
            Assert.True(held[0].GoesOn && held[0].Text == GeminiTurnErrors.GoOn);
            var reset = Now.AddMinutes(61);
            Assert.Equal((reset, true), again.Holds("a", Now.AddMinutes(2)));
            Assert.Equal((null, false), again.Holds("b", Now.AddMinutes(2)));
            Assert.Equal(GeminiTurnErrors.Action.None, again.Stopped("a", Refused(" Resets in 57m."), Now.AddMinutes(3)));
            Assert.Equal((reset, false), again.Holds("a", Now.AddMinutes(4)));
            // The time has come: the host is asked once more, then it goes on.
            Assert.Equal((reset, true), again.Holds("a", reset));
            Assert.Equal((null, false), again.Holds("a", reset.AddSeconds(20)));
            // Kept after the reset it waits for nothing.
            Assert.Null(again.Keep(held[0], reset.AddSeconds(20)).NotBefore);
        }
        finally
        {
            Directory.Delete(Path.GetDirectoryName(file)!, true);
        }
    }

    static Quota.Refusal? Host(string antigravity) => Quota.RefusalOf(System.Text.Json.Nodes.JsonNode.Parse(
        "{\"schema\":1,\"providers\":[{\"id\":\"codex\",\"windows\":[]},{\"id\":\"antigravity\",\"windows\":[]" + antigravity + "}]}"), "antigravity");

    [Fact]
    public void The_time_the_host_keeps_counts_and_a_reset_credit_ends_the_limit_early()
    {
        var errors = new GeminiTurnErrors();
        errors.Stopped("a", Refused(" Resets in 1h."), Now);
        errors.Stopped("b", Refused(" Resets in 1h."), Now);
        var reset = Now.AddMinutes(50);
        errors.HostSays("a", Host($",\"refused\":{{\"at\":{Now.ToUnixTimeSeconds()},\"until\":{reset.ToUnixTimeSeconds()}}}")!.Value);
        Assert.Equal(reset.AddMinutes(1), errors.LimitedUntil("a", Now));
        // Without a time it says nothing new.
        errors.HostSays("a", Host(",\"refused\":{\"at\":1,\"until\":null}")!.Value);
        Assert.Equal(reset.AddMinutes(1), errors.LimitedUntil("a", Now));
        errors.HostSays("a", Host("")!.Value);
        Assert.Null(errors.LimitOf("a"));
        // An older host that keeps none does not end one.
        errors.HostSays("b", Host("")!.Value);
        Assert.NotNull(errors.LimitedUntil("b", Now));
        Assert.Null(Quota.RefusalOf(null, "antigravity"));
    }
}
