using System.Text.Json.Nodes;
using Xunit;

namespace Reframe.Shell.Tests;

public class AgentDeliveryTests
{
    [Fact]
    public void PreparedWaiting_broadcast_returns_no_without_enqueuing()
    {
        var enqueued = 0;
        var result = ShellController.ResolvePreparedWaiting(
            queued: false,
            requeue: true,
            text: "custom broadcast",
            enqueueNotice: () => enqueued++);

        Assert.Equal(ShellController.Typed.No, result);
        Assert.Equal(0, enqueued);
    }

    [Fact]
    public void PreparedWaiting_batch_returns_held_without_duplicate_enqueue()
    {
        var enqueued = 0;
        var result = ShellController.ResolvePreparedWaiting(
            queued: true,
            requeue: false,
            text: "batched task",
            enqueueNotice: () => enqueued++);

        Assert.Equal(ShellController.Typed.Held, result);
        Assert.Equal(0, enqueued);
    }

    [Fact]
    public void PreparedWaiting_direct_queued_notice_enqueues_once_and_batch_retry_keeps_single_entry()
    {
        var enqueued = 0;
        var first = ShellController.ResolvePreparedWaiting(
            queued: true,
            requeue: true,
            text: "thread result notice",
            enqueueNotice: () => enqueued++);

        Assert.Equal(ShellController.Typed.Held, first);
        Assert.Equal(1, enqueued);

        // Retrying the retained notice through the batch path (requeue: false) while still prepared does not duplicate it.
        var retry = ShellController.ResolvePreparedWaiting(
            queued: true,
            requeue: false,
            text: "thread result notice",
            enqueueNotice: () => enqueued++);

        Assert.Equal(ShellController.Typed.Held, retry);
        Assert.Equal(1, enqueued);

        // Slash commands are not enqueued as notices.
        var slash = ShellController.ResolvePreparedWaiting(
            queued: true,
            requeue: true,
            text: "/goal continue",
            enqueueNotice: () => enqueued++);

        Assert.Equal(ShellController.Typed.No, slash);
        Assert.Equal(1, enqueued);
    }

    [Fact]
    public async Task AgentDeliveryTracker_accepts_on_admitted_and_ignores_stale_instances()
    {
        var tracker = new AgentDeliveryTracker();
        var pending = tracker.Begin("sess-1", 2);

        // Stale instance events must not resolve the current turn.
        tracker.OnAdmitted("sess-1", 1);
        tracker.OnDone("sess-1", 1, new JsonObject { ["admitted"] = false, ["error"] = "stale" });
        Assert.False(pending.IsCompleted);

        tracker.OnAdmitted("sess-1", 2);
        Assert.Equal(AgentSubmitOutcome.Accepted, await pending);

        // Once admitted, a subsequent turn failure or disconnect must not flip the delivery result.
        tracker.OnDone("sess-1", 2, new JsonObject { ["admitted"] = true, ["error"] = "provider failed" });
        tracker.Cancel("sess-1", 2);
        Assert.Equal(AgentSubmitOutcome.Accepted, await pending);
    }

    [Fact]
    public async Task AgentDeliveryTracker_fails_on_pre_dispatch_done_or_disconnect()
    {
        var tracker = new AgentDeliveryTracker();

        // Early pre-dispatch refusal before awaiting.
        var refused = tracker.Begin("sess-1", 1);
        tracker.OnDone("sess-1", 1, new JsonObject
        {
            ["admitted"] = false,
            ["error"] = "Hooks and MCP servers need approval in an interactive turn; none started",
        });
        Assert.Equal(AgentSubmitOutcome.Failed, await refused);

        // Local completion without error counts as accepted.
        var localOk = tracker.Begin("sess-1", 2);
        tracker.OnDone("sess-1", 2, new JsonObject
        {
            ["admitted"] = true,
            ["error"] = null,
        });
        Assert.Equal(AgentSubmitOutcome.Accepted, await localOk);

        // Disconnect / session close before admission fails without replay.
        var disconnected = tracker.Begin("sess-1", 3);
        tracker.Cancel("sess-1", 3);
        Assert.Equal(AgentSubmitOutcome.Failed, await disconnected);
    }
}
