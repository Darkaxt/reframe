using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class IdleClockTests
{
    static readonly DateTimeOffset T0 = new(2026, 12, 27, 0, 0, 0, TimeSpan.Zero);

    [Fact]
    public void Idle_time_counts_from_the_last_use()
    {
        var clock = new IdleClock();
        clock.Used("a", T0);
        Assert.Equal(TimeSpan.FromMinutes(59), clock.IdleFor("a", T0.AddMinutes(59)));
        clock.Used("a", T0.AddMinutes(59));
        Assert.Equal(TimeSpan.FromMinutes(1), clock.IdleFor("a", T0.AddMinutes(60)));
        // Its transcript, read before it is ended, does not move the time Reframe saw itself.
        clock.Start("a", T0, T0.AddMinutes(60));
        Assert.Equal(TimeSpan.FromMinutes(1), clock.IdleFor("a", T0.AddMinutes(60)));
    }

    /// <summary>Reframe restarted: a thread idle since long before is not given another hour.</summary>
    [Fact]
    public void A_thread_that_ran_before_counts_from_its_last_use()
    {
        var clock = new IdleClock();
        Assert.Null(clock.IdleFor("a", T0));
        clock.Start("a", T0, T0.AddHours(3));
        Assert.Equal(TimeSpan.FromHours(3), clock.IdleFor("a", T0.AddHours(3)));
        clock.Start("ahead", T0.AddHours(1), T0);
        Assert.Equal(TimeSpan.Zero, clock.IdleFor("ahead", T0));
    }

    /// <summary>Ended and resumed: the time before does not count.</summary>
    [Fact]
    public void A_thread_that_ended_is_forgotten()
    {
        var clock = new IdleClock();
        clock.Used("a", T0);
        clock.Used("b", T0);
        clock.Keep(id => id == "b");
        Assert.Null(clock.IdleFor("a", T0.AddHours(2)));
        Assert.Equal(TimeSpan.FromHours(2), clock.IdleFor("b", T0.AddHours(2)));
    }
}
