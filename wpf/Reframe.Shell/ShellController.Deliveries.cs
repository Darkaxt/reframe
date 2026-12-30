using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What a thread says of its deliveries with a request of its thread tools (<see cref="Deliveries"/>).</summary>
sealed partial class ShellController
{
    /// <summary>Shows the user how a delivery ended or why there is a second one, and notes the workers that got work for another.</summary>
    void DeliveryAsked(JsonObject asked)
    {
        if ((string?)asked["sessionId"] is not { Length: > 0 } id || !State.Sessions.TryGetValue(id, out var asker)) return;
        var payload = asked["payload"];
        if (Deliveries.Notice(payload, StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd)) is { } told)
        {
            Log($"delivery: {id}: {told.Title}: {told.Body.ReplaceLineEndings(" ")}");
            toasts?.Show(Deliveries.ToastId(id, DateTimeOffset.Now.ToUnixTimeMilliseconds()), told.Title, told.Body);
        }
        var (workers, delivers) = Deliveries.Moved(payload);
        var moved = workers.Select(w => State.Sessions.GetValueOrDefault(w)).OfType<SessionRecord>()
            .Where(w => SidebarDrop.ShownParent(w, State.Sessions) == id).ToList();
        foreach (var worker in moved) worker.Delivers = delivers;
        if (moved.Count > 0) Saved();
    }
}
