using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

internal sealed class AgentDeliveryTracker
{
    readonly Dictionary<(string Id, int Instance), TaskCompletionSource<AgentSubmitOutcome>> pending = [];

    public Task<AgentSubmitOutcome> Begin(string id, int instance)
    {
        Cancel(id, instance, AgentSubmitOutcome.Failed);
        var tcs = new TaskCompletionSource<AgentSubmitOutcome>(TaskCreationOptions.RunContinuationsAsynchronously);
        pending[(id, instance)] = tcs;
        return tcs.Task;
    }

    public void OnAdmitted(string id, int instance)
    {
        if (pending.Remove((id, instance), out var tcs))
            tcs.TrySetResult(AgentSubmitOutcome.Accepted);
    }

    public void OnDone(string id, int instance, JsonObject data)
    {
        if (!pending.Remove((id, instance), out var tcs)) return;
        var admitted = (bool?)data["admitted"] == true || (string?)data["error"] is null;
        tcs.TrySetResult(admitted ? AgentSubmitOutcome.Accepted : AgentSubmitOutcome.Failed);
    }

    public void Cancel(string id, int instance, AgentSubmitOutcome outcome = AgentSubmitOutcome.Failed)
    {
        if (pending.Remove((id, instance), out var tcs))
            tcs.TrySetResult(outcome);
    }
}

sealed partial class ShellController
{
    readonly AgentDeliveryTracker agentDelivery = new();

    internal static Typed ResolvePreparedWaiting(bool queued, bool requeue, string text, Action? enqueueNotice)
    {
        if (!queued) return Typed.No;
        if (!requeue) return Typed.Held;
        if (text.StartsWith('/') || text == Starting) return Typed.No;
        enqueueNotice?.Invoke();
        return Typed.Held;
    }

    Typed HandleAgentPreparedWaiting(SessionRecord agent, string text, bool queued, bool requeue) =>
        ResolvePreparedWaiting(queued, requeue, text, () => QueueNotice(agent, text, "prepared resources wait for a manual turn"));
}
