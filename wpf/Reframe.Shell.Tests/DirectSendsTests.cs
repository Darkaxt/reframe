using Reframe.Shell.Core;
using Xunit;

namespace Reframe.Shell.Tests;

/// <summary>A note, a broadcast or a first brief that is typed in directly has one owner, which keeps it once (#1018).</summary>
public class DirectSendsTests
{
    static readonly DateTimeOffset Now = new(2026, 12, 30, 1, 0, 0, TimeSpan.Zero);
    static readonly HeldMessage Brief = new("a", "Worker", "", "Reframe", "The task", Now.ToUnixTimeMilliseconds(), KeptSince: Now.ToUnixTimeMilliseconds());
    static readonly UnsureDelivery Pasted = new(new SentText("The task"), Now, 7, Entered: false), Entered = Pasted with { Since = Now.AddSeconds(1), Entered = true };

    static UnsureDelivery? AsIs(string sessionId, UnsureDelivery? record) => record;

    [Fact]
    public void A_stop_before_the_proof_wait_ends_keeps_it_once_with_its_time_and_process()
    {
        var sends = new DirectSends();
        var stays = 0;
        var send = sends.Begin(Brief, () => stays++);
        send.Record = Pasted;
        sends.Noted("a", Pasted, Entered);
        // Another thread's, and an older record's, are not this one's.
        sends.Noted("b", Entered, Pasted);
        sends.Noted("a", Pasted, Pasted with { Own = false });
        var held = Assert.Single(sends.Stop(AsIs));
        Assert.Equal(Entered, held.Unsure());
        Assert.Equal(Brief, held.With(null));
        // Its wait ends while Reframe stops, however it does.
        Assert.Null(sends.End(send, waits: false, unsure: true));
        Assert.Null(sends.End(send, waits: true, unsure: false));
        Assert.Empty(sends.Stop(AsIs));
        // Nor does it wait with its sender then: the stop has it.
        Assert.Equal(0, stays);
    }

    [Fact]
    public void A_stop_after_the_proof_wait_ended_finds_it_in_the_queue_only()
    {
        var sends = new DirectSends();
        var stays = 0;
        var send = sends.Begin(Brief, () => stays++);
        send.Record = Entered;
        Assert.Equal(Entered, sends.End(send, waits: false, unsure: true)!.Unsure());
        Assert.Empty(sends.Stop(AsIs));
        // Taken: nothing is kept of it.
        send = sends.Begin(Brief, () => stays++);
        send.Record = Entered;
        Assert.Null(sends.End(send, waits: false, unsure: false));
        Assert.Empty(sends.Stop(AsIs));
        Assert.Equal(0, stays);
        // A first brief that has to wait stays with its thread: not in the queue.
        Assert.Null(sends.End(sends.Begin(Brief, () => stays++), waits: true, unsure: false));
        Assert.Empty(sends.Stop(AsIs));
        Assert.Equal(1, stays);
    }

    /// <summary>It waits for the thread's prompt still, or was taken out again: a message as any other.</summary>
    [Fact]
    public void What_was_not_sent_waits_without_a_record()
    {
        var sends = new DirectSends();
        sends.Begin(Brief);
        var other = sends.Begin(Brief with { TargetId = "b" });
        other.Record = Pasted;
        Assert.Equal(Brief with { TargetId = "b" }, sends.End(other, waits: true, unsure: false));
        Assert.Equal(Brief, Assert.Single(sends.Stop(AsIs)));
    }

    /// <summary>A broadcast, or what follows something else, is accepted, and the prompt is still looked at when Reframe stops (#1018). What goes on
    /// afterwards has the same owner and adds nothing, whether the look has let it or not.</summary>
    [Theory]
    [InlineData(true, false)]
    [InlineData(false, true)]
    [InlineData(false, false)]
    public async Task A_stop_while_the_prompt_is_looked_at_keeps_it_once(bool waits, bool unsure)
    {
        var sends = new DirectSends();
        var look = new TaskCompletionSource();
        async Task<HeldMessage?> GoesOnAsync()
        {
            var send = sends.Begin(Brief with { Theirs = true });
            await look.Task;
            send.Record = Pasted;
            return sends.End(send, waits, unsure);
        }
        var late = GoesOnAsync();
        Assert.Equal(Brief with { Theirs = true }, Assert.Single(sends.Stop(AsIs)));
        look.SetResult();
        Assert.Null(await late);
        Assert.Empty(sends.Stop(AsIs));
    }

    /// <summary>The wake-ups that Reframe gives instead of the thread's client.</summary>
    [Fact]
    public void A_carried_wake_up_is_kept_over_a_stop()
    {
        var folder = Directory.CreateTempSubdirectory("reframe-wakeups-").FullName;
        try
        {
            var file = Path.Combine(folder, CarriedWakeups.FileName);
            Assert.Empty(CarriedWakeups.Load(file));
            var all = new Dictionary<string, Wakeup> { ["a"] = new(Now, "a build", "Look at the build.") };
            CarriedWakeups.Save(file, all);
            Assert.Equal(all, CarriedWakeups.Load(file));
            CarriedWakeups.Save(file, new Dictionary<string, Wakeup>());
            Assert.Empty(CarriedWakeups.Load(file));
            CarriedWakeups.Save(file, new Dictionary<string, Wakeup>());
            Assert.Empty(Directory.GetFiles(folder));
        }
        finally
        {
            Directory.Delete(folder, true);
        }
    }

    /// <summary>Reframe stops at any moment after a thread's old client was told to end, and nothing was carried for it before (#1027).</summary>
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public void A_stop_while_a_client_is_replaced_keeps_its_wake_up(bool runs)
    {
        var folder = Directory.CreateTempSubdirectory("reframe-wakeups-").FullName;
        try
        {
            var file = Path.Combine(folder, CarriedWakeups.FileName);
            var wake = new Wakeup(Now, "a build", "Look at the build.");
            var all = CarriedWakeups.Load(file);
            Assert.Empty(all);
            var earlier = CarriedWakeups.Replacing(all, "a", wake);
            // The stop comes before the new client is known to run; the replacement ends after that, however it does.
            CarriedWakeups.Save(file, all);
            Assert.Equal(wake, Assert.Single(CarriedWakeups.Load(file)).Value);
            CarriedWakeups.Replaced(all, "a", wake, earlier, runs, stops: true);
            CarriedWakeups.Save(file, all);
            Assert.Equal(wake, Assert.Single(CarriedWakeups.Load(file)).Value);
        }
        finally
        {
            Directory.Delete(folder, true);
        }
    }

    [Fact]
    public void A_replacement_that_failed_leaves_what_was_carried_before()
    {
        Wakeup wake = new(Now, null, "Look."), older = new(Now.AddHours(-1), null, "Earlier."), newer = new(Now.AddHours(1), null, "Later.");
        Dictionary<string, Wakeup> After(Wakeup? before, Wakeup? its, bool runs, Wakeup? meanwhile = null)
        {
            var all = new Dictionary<string, Wakeup>();
            if (before is not null) all["a"] = before;
            var earlier = CarriedWakeups.Replacing(all, "a", its);
            if (meanwhile is not null) all["a"] = meanwhile;
            CarriedWakeups.Replaced(all, "a", its, earlier, runs, stops: false);
            return all;
        }
        Assert.Empty(After(null, wake, runs: false));
        Assert.Equal(wake, After(null, wake, runs: true)["a"]);
        Assert.Equal(older, After(older, wake, runs: false)["a"]);
        Assert.Equal(wake, After(older, wake, runs: true)["a"]);
        // It had none of its own, or a newer one came meanwhile.
        Assert.Equal(older, After(older, null, runs: false)["a"]);
        Assert.Equal(newer, After(null, wake, runs: false, meanwhile: newer)["a"]);
    }

    /// <summary>The user's keys are not known to the next start: they end the record as it is kept.</summary>
    [Fact]
    public void A_stop_asks_what_of_the_record_still_holds()
    {
        var sends = new DirectSends();
        sends.Begin(Brief).Record = Entered;
        Assert.False(Assert.Single(sends.Stop((_, record) => record?.After(null, 7, Now.AddMinutes(1)))).Unsure()!.Own);
    }

    /// <summary>The connection is not open as it begins, or it closes while the prompt is waited for.</summary>
    [Fact]
    public void What_could_not_be_written_waits_only_for_a_thread_that_runs()
    {
        static bool Waits(string text, bool writable = true, bool inReframe = true, bool runs = true) => DirectSends.WaitsUnwritten(new SentText(text), writable, inReframe, runs);
        var sends = new DirectSends();
        Assert.Equal(Brief, sends.End(sends.Begin(Brief), Waits(Brief.Text), unsure: false));
        // Its thread ended, was deleted, or this Reframe only looks on.
        Assert.Null(sends.End(sends.Begin(Brief), Waits(Brief.Text, runs: false), unsure: false));
        Assert.False(Waits(Brief.Text, inReframe: false));
        Assert.False(Waits(Brief.Text, writable: false));
        Assert.False(Waits("/model neon"));
        Assert.False(Waits(SentText.Starting));
    }

    [Theory]
    // A note, a broadcast, a message of the chat: every text.
    [InlineData("Go on.", false, false, true)]
    [InlineData("/goal Finish it", false, false, true)]
    // Continue and the pause request.
    [InlineData("Go on.", true, false, false)]
    [InlineData("/model neon", false, false, false)]
    // The starting message goes in only while its thread starts.
    [InlineData(SentText.Starting, false, true, false)]
    [InlineData(SentText.Starting, false, false, true)]
    [InlineData("The task", false, true, true)]
    public void A_pause_holds_every_text_but_the_named_ones(string text, bool exempt, bool starts, bool held)
    {
        Assert.Equal(held, SendCheck.HeldByPause(new SentText(text), paused: true, exempt, starts));
        Assert.False(SendCheck.HeldByPause(new SentText(text), paused: false, exempt, starts));
    }
}
