using System.IO;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What a thread says of its deliveries with a request of its thread tools (<see cref="Deliveries"/>).</summary>
sealed partial class ShellController
{
    /// <summary>The request was refused, so nothing changed. Called before the asking thread is told, which may ask again at once: the
    /// host waits for this.</summary>
    void DeliveryRefused(JsonObject asked) => SettleDelivery(asked, accepted: false);

    /// <summary>The thread is made, or the message accepted: records what changed, shows the user how a delivery ended or why there is a
    /// second one, and notes the workers that got work for another.</summary>
    void DeliveryAccepted(JsonObject asked)
    {
        SettleDelivery(asked, accepted: true);
        if ((string?)asked["sessionId"] is not { Length: > 0 } id || !State.Sessions.TryGetValue(id, out var asker)) return;
        var payload = asked["payload"];
        if (Deliveries.Notice(payload, StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd)) is { } told)
        {
            Log($"delivery: {id}: {told.Title}: {told.Body.ReplaceLineEndings(" ")}");
            toasts?.Show(Deliveries.ToastId(id, DateTimeOffset.Now.ToUnixTimeMilliseconds()), told.Title, told.Body);
        }
        var moved = false;
        foreach (var (worker, delivers) in Deliveries.Moved(payload))
        {
            if (!State.Sessions.TryGetValue(worker, out var record) || SidebarDrop.ShownParent(record, State.Sessions) != id) continue;
            record.Delivers = delivers;
            moved = true;
        }
        if (moved) Saved();
    }

    void SettleDelivery(JsonObject asked, bool accepted)
    {
        if ((string?)asked["sessionId"] is not { Length: > 0 } id) return;
        try
        {
            if (Deliveries.Settle(asked["payload"], id, accepted, App.ProfileDir)) Log($"delivery: {id}: {(accepted ? "recorded" : "refused, nothing changed")}");
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            Log($"delivery: {id}: not recorded: {e.Message}");
            if (accepted && Runs(id)) _ = TypeIntoAsync(id, $"[Reframe: {Deliveries.NotRecorded(e.Message)}]");
        }
    }
}
