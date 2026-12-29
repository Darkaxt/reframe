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

    static string Quota(string reset) => $"generating and executing: transport error (ResourceExhausted, HTTP 429): Individual quota reached. Please upgrade your subscription to increase your limits.{reset}";

    [Theory]
    [InlineData(" Resets in 34m42s.", 34 * 60 + 42)]
    [InlineData(" Resets in 4h0m12s.", 4 * 3600 + 12)]
    [InlineData(" Resets in 2d3h.", 51 * 3600)]
    [InlineData(" Resets in 9s.", 9)]
    [InlineData(" Resets in 12.5s.", 12)]
    public void A_refusal_for_the_limit_waits_for_the_reset_and_is_told_once(string reset, int seconds)
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.Wait, errors.Stopped("a", Quota(reset), Now));
        var until = Now.AddSeconds(seconds + 60);
        Assert.Equal(until, errors.LimitedUntil("a", Now));
        Assert.Null(errors.LimitedUntil("b", Now));
        // Refused again for the same reset: known.
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", Quota(reset), Now.AddSeconds(2)));
        // The reset passed; the next one is another.
        Assert.Null(errors.LimitedUntil("a", until.AddSeconds(3)));
        Assert.Equal(GeminiTurnErrors.Action.Wait, errors.Stopped("a", Quota(" Resets in 5h."), until.AddMinutes(1)));
    }

    [Fact]
    public void A_refusal_without_a_time_is_reported_once_and_not_retried()
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.NoTime, errors.Stopped("a", Quota(""), Now));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", Quota(""), Now));
        Assert.Null(errors.LimitedUntil("a", Now));
        // Another error that names no limit goes on at once, as before.
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("b", "RESOURCE_EXHAUSTED: the model is overloaded", Now));
    }

    [Fact]
    public void A_turn_that_ends_well_ends_the_limit_and_a_restart_does_not()
    {
        var errors = new GeminiTurnErrors();
        errors.Stopped("a", Quota(" Resets in 1h."), Now);
        var until = errors.LimitedUntil("a", Now)!.Value;
        var again = new GeminiTurnErrors();
        again.Restore("a", until);
        Assert.Equal(until, again.LimitedUntil("a", Now));
        Assert.Equal(GeminiTurnErrors.Action.None, again.Stopped("a", Quota(" Resets in 59m."), Now.AddMinutes(1)));
        Assert.Equal(GeminiTurnErrors.Action.None, again.Stopped("a", null, Now.AddMinutes(5)));
        Assert.Null(again.LimitedUntil("a", Now));
    }
}
