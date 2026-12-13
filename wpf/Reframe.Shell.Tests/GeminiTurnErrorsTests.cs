using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class GeminiTurnErrorsTests
{
    [Fact]
    public void The_first_error_retries_the_second_in_a_row_reports_and_a_clean_stop_starts_over()
    {
        var errors = new GeminiTurnErrors();
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", null));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("a", "NOT_FOUND (code 404)"));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("b", "NOT_FOUND (code 404)"));
        Assert.Equal(GeminiTurnErrors.Action.Report, errors.Stopped("a", "NOT_FOUND (code 404)"));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", "NOT_FOUND (code 404)"));
        Assert.Equal(GeminiTurnErrors.Action.None, errors.Stopped("a", ""));
        Assert.Equal(GeminiTurnErrors.Action.Retry, errors.Stopped("a", "UNAVAILABLE"));
        Assert.Contains("\"touch\"", GeminiTurnErrors.Report("touch", "UNAVAILABLE"));
        Assert.Contains("404", GeminiTurnErrors.Retry("404"));
    }
}
