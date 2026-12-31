using Xunit;

namespace Reframe.Shell.Tests;

public sealed class ForegroundExitTests
{
    [Theory]
    [InlineData("busy", null)] // tile closed during an active turn
    [InlineData("busy", "A turn is already running")]
    [InlineData("idle", "A turn is already running")] // turn completes before the RPC refusal returns
    [InlineData("idle", "Session is busy")] // preview worker loses the host lifecycle lock
    public void BusyExitBlocksTheDecisionAndTellsTheUserHowToRetry(string status, string? error)
    {
        var block = Assert.IsType<string>(ShellController.ForegroundExitBlock(status, error, sameWorktreeRevision: true));
        Assert.Contains("Wait", block);
        Assert.Contains("interrupt", block);
        Assert.Contains("retry", block);
        Assert.Null(ShellController.ForegroundExitBlock("idle", null, sameWorktreeRevision: true));
    }

    [Fact]
    public void ANewWorktreeRevisionRequiresAFreshDecisionEvenWhenNowIdle()
    {
        var block = Assert.IsType<string>(ShellController.ForegroundExitBlock("idle", null, sameWorktreeRevision: false));
        Assert.Contains("Retry", block);
    }
}
