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

    /// <summary>A snapshot's replay at the size the session had, after the tile was fitted.</summary>
    [Fact]
    public void AnIgnoredSizeIsNeitherSentNorRemembered()
    {
        var size = new FittedSize();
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
        var size = new FittedSize();
        size.Offer(71, 207);
        size.Hold();
        size.Offer(25, 80);
        Assert.Null(size.Release(false));
        Assert.Null(size.Offer(71, 207));
    }

    [Fact]
    public void A_size_the_session_never_got_is_sent_again()
    {
        var size = new FittedSize();
        Assert.Equal((69u, 207u), size.Offer(69, 207));
        size.Known(2, 55);
        Assert.Equal((69u, 207u), size.Offer(69, 207));
        size.Known(69, 207);
        Assert.Null(size.Offer(69, 207));
    }

    [Fact]
    public void A_hidden_terminals_early_size_is_sent_once_when_the_session_is_known()
    {
        var size = new FittedSize();
        size.Offer(69, 207);
        size.Known(2, 55);
        Assert.Equal((69u, 207u), size.Missed(false));
        // A later snapshot (another window sized the session) does not bring it back.
        size.Known(40, 100);
        Assert.Null(size.Missed(false));
    }

    [Theory]
    [InlineData(69, 207, false)] // the session has it
    [InlineData(2, 55, true)] // just fitted to its tile
    public void An_early_size_is_not_sent_again(uint rows, uint columns, bool fitted)
    {
        var size = new FittedSize();
        size.Offer(69, 207);
        size.Known(rows, columns);
        Assert.Null(size.Missed(fitted));
    }

    [Fact]
    public void A_tile_without_its_place_does_not_shrink_the_session()
    {
        var size = new FittedSize();
        size.Known(69, 207);
        Assert.Null(size.Missed(false));
        size = new FittedSize();
        size.Offer(2, 55);
        size.Known(69, 207);
        Assert.Null(size.Missed(false));
    }
}
