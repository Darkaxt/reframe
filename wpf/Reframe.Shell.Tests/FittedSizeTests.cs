using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class FittedSizeTests
{
    /// <summary>A terminal whose session's snapshot is in.</summary>
    static FittedSize Attached()
    {
        var size = new FittedSize();
        size.Known(32, 120);
        return size;
    }

    /// <summary>The tile is laid out before the snapshot arrives, and may be hidden by the time it does: nothing is sent
    /// before it, and one still shown is fitted after it.</summary>
    [Fact]
    public void NothingIsSentBeforeTheSnapshot()
    {
        var size = new FittedSize();
        Assert.Null(size.Offer(71, 205));
        size.Hold();
        size.Offer(71, 205);
        Assert.Null(size.Release(true));
        Assert.Equal(0, size.Columns);
        size.Known(32, 120);
        Assert.Equal(120, size.Columns);
        size.Ignore(() => Assert.Null(size.Offer(32, 120)));
        Assert.Equal((71u, 205u), size.Offer(71, 205));
        Assert.Null(size.Offer(71, 205));
    }

    [Fact]
    public void OnlyAChangeOfSizeIsSent()
    {
        var size = Attached();
        Assert.Equal((71u, 207u), size.Offer(71, 207));
        Assert.Null(size.Offer(71, 207));
        Assert.Equal((71u, 100u), size.Offer(71, 100));
        Assert.Equal(100, size.Columns);
    }

    /// <summary>A thread shown again whose font was set anew: 205 columns (without the scrollbar's), then 207 again.</summary>
    [Fact]
    public void StepsThatEndAtTheSameSizeSendNothing()
    {
        var size = Attached();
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
        var size = Attached();
        size.Offer(71, 207);
        size.Hold();
        size.Offer(60, 180);
        size.Offer(60, 182);
        Assert.Equal((60u, 182u), size.Release(true));
        Assert.Null(size.Offer(60, 182));
    }

    /// <summary>A snapshot's replay at the size the session had, after the tile was fitted.</summary>
    [Fact]
    public void AnIgnoredSizeIsNeitherSentNorRemembered()
    {
        var size = Attached();
        size.Offer(71, 207);
        size.Ignore(() => Assert.Null(size.Offer(24, 80)));
        Assert.Null(size.Offer(71, 207));
        size.Hold();
        size.Offer(60, 182);
        Assert.Throws<InvalidOperationException>(() => size.Ignore(() =>
        {
            size.Offer(24, 80);
            throw new InvalidOperationException();
        }));
        Assert.Equal((60u, 182u), size.Release(true));
    }

    [Fact]
    public void AHiddenTerminalsStepsAreDropped()
    {
        var size = Attached();
        size.Offer(71, 207);
        size.Hold();
        size.Offer(25, 80);
        Assert.Null(size.Release(false));
        Assert.Null(size.Offer(71, 207));
    }

    [Fact]
    public void A_size_the_session_never_got_is_sent_again()
    {
        var size = Attached();
        Assert.Equal((69u, 207u), size.Offer(69, 207));
        size.Known(2, 55);
        Assert.Equal((69u, 207u), size.Offer(69, 207));
        size.Known(69, 207);
        Assert.Null(size.Offer(69, 207));
    }
}
