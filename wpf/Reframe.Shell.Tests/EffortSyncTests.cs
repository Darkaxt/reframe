using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

public class EffortSyncTests
{
    [Fact]
    public void An_effort_typed_in_the_thread_becomes_the_records()
    {
        // Launched at low, then /effort high: the first turn read after a shell start already shows it.
        Assert.Equal("high", EffortSync.Changed("low", null, "high", movedByDefaults: false));
        // Seen low before, high now.
        Assert.Equal("high", EffortSync.Changed("low", "low", "high", movedByDefaults: false));
        // A thread on the default effort that changes it.
        Assert.Equal("xhigh", EffortSync.Changed(null, "high", "xhigh", movedByDefaults: false));
    }

    [Fact]
    public void Leaves_the_record_when_nothing_was_typed()
    {
        Assert.Null(EffortSync.Changed("high", "low", "high", movedByDefaults: false));
        Assert.Null(EffortSync.Changed("low", "high", "high", movedByDefaults: false));
        // The defaults moved the record; the running process keeps the old effort until its next start.
        Assert.Null(EffortSync.Changed("medium", null, "low", movedByDefaults: true));
        // A default effort seen for the first time is not a choice.
        Assert.Null(EffortSync.Changed(null, null, "high", movedByDefaults: false));
        Assert.Null(EffortSync.Changed("low", null, "turbo", movedByDefaults: false));
        Assert.Null(EffortSync.Changed("low", null, null, movedByDefaults: false));
    }
}

public class TurnEndTests
{
    static SessionStatus S(string status, string? notify = null) => new("s", 1, status, null, null, null, notify);

    [Fact]
    public void A_turn_that_ends_with_background_work_running_is_read_too()
    {
        // A thread that always leaves a shell or monitor running never gets "done": its /model and /effort must still sync.
        Assert.True(TurnEnd.Ended(S("busy"), S("background")));
        Assert.True(TurnEnd.Ended(S("busy"), S("idle", "done")));
        Assert.True(TurnEnd.Ended(null, S("background")));
    }

    [Fact]
    public void Repeated_background_statuses_are_one_turn_end()
    {
        Assert.False(TurnEnd.Ended(S("background"), S("background")));
        // Its background work ending later says "done": read again (cheap, and it may have run another turn).
        Assert.True(TurnEnd.Ended(S("background"), S("idle", "done")));
        Assert.False(TurnEnd.Ended(S("idle"), S("busy")));
        Assert.False(TurnEnd.Ended(S("busy"), S("waiting", "waiting")));
    }
}
