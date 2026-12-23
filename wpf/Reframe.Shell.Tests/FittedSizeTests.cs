using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class FittedSizeTests
{
    [Fact]
    public void OnlyAChangeOfSizeIsSent()
    {
        var size = new FittedSize();
        Assert.Equal((71u, 207u), size.Offer(71, 207));
        Assert.Null(size.Offer(71, 207));
        Assert.Equal((71u, 100u), size.Offer(71, 100));
    }

    /// <summary>A thread shown again whose font was set anew: 205 columns (without the scrollbar's), then 207 again.</summary>
    [Fact]
    public void StepsThatEndAtTheSameSizeSendNothing()
    {
        var size = new FittedSize();
        size.Offer(71, 207);
        size.Hold();
        Assert.Null(size.Offer(71, 205));
        Assert.Null(size.Offer(71, 205));
        Assert.Null(size.Offer(71, 207));
        Assert.Null(size.Release(true));
        Assert.Null(size.Offer(71, 207));
    }

    [Fact]
    public void StepsToAnotherSizeSendOnlyTheLast()
    {
        var size = new FittedSize();
        size.Offer(71, 207);
        size.Hold();
        size.Offer(60, 180);
        size.Offer(60, 182);
        Assert.Equal((60u, 182u), size.Release(true));
        Assert.Null(size.Offer(60, 182));
    }

    [Fact]
    public void AHiddenTerminalsStepsAreDropped()
    {
        var size = new FittedSize();
        size.Offer(71, 207);
        size.Hold();
        size.Offer(25, 80);
        Assert.Null(size.Release(false));
        Assert.Null(size.Offer(71, 207));
    }
}
