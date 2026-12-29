using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    readonly GeminiTurnErrors turnErrors = new();

    /// <summary>agy's Stop for a Gemini thread (its own conversation's: the host drops its subagents'): a turn that ended in
    /// an error has the thread go on once, and a second in a row tells the thread that opened it, which otherwise waits
    /// for a report that does not come. One refused for its provider's limit goes on after the reset (<see cref="LimitReachedAsync"/>).</summary>
    void GeminiStopped(JsonObject hook)
    {
        if (!Writable || (string?)hook["sessionId"] is not { Length: > 0 } id) return;
        if (!State.Sessions.TryGetValue(id, out var record) || record.Launch.Provider != "gemini") return;
        var error = (string?)hook["payload"]?["error"];
        if (string.IsNullOrWhiteSpace(error)) WentOn(id);
        switch (turnErrors.Stopped(id, error, DateTimeOffset.Now))
        {
            case GeminiTurnErrors.Action.Wait or GeminiTurnErrors.Action.NoTime:
                _ = CloseLimitMenuAsync(id);
                _ = LimitReachedAsync(record, error!, firstPrompts.ContainsKey(id));
                break;
            case GeminiTurnErrors.Action.Retry:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error ({error}); having it continue");
                _ = TypeIntoAsync(id, GeminiTurnErrors.Retry(error!));
                break;
            case GeminiTurnErrors.Action.Report:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error again ({error}); telling {SidebarDrop.ShownParent(record, State.Sessions) ?? "the user"}");
                toasts?.Show(id, $"Thread stopped on an error: {record.Name}", error!.Length > 200 ? error[..200] + "…" : error);
                if (SidebarDrop.ShownParent(record, State.Sessions) is { } opener && FirstTold(id, opener))
                    _ = TypeIntoAsync(opener, GeminiTurnErrors.Report(record.Name ?? id, error));
                break;
        }
    }
}
