using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    readonly GeminiTurnErrors turnErrors = new();

    /// <summary>agy's Stop for a Gemini thread (its own conversation's: the host drops its subagents'): a turn that ended in
    /// an error has the thread go on once, and a second in a row tells the thread that opened it, which otherwise waits
    /// for a report that does not come.</summary>
    void GeminiStopped(JsonObject hook)
    {
        if (!Writable || (string?)hook["sessionId"] is not { Length: > 0 } id) return;
        if (!State.Sessions.TryGetValue(id, out var record) || record.Launch.Provider != "gemini") return;
        var error = (string?)hook["payload"]?["error"];
        switch (turnErrors.Stopped(id, error))
        {
            case GeminiTurnErrors.Action.None when string.IsNullOrWhiteSpace(error):
                GeminiGoalStopped(record);
                break;
            case GeminiTurnErrors.Action.Retry:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error ({error}); having it continue");
                _ = TypeIntoAsync(id, GeminiTurnErrors.Retry(error!));
                break;
            case GeminiTurnErrors.Action.Report:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error again ({error}); telling {record.OpenedBy ?? "the user"}");
                toasts?.Show(id, $"Thread stopped on an error: {record.Name}", error!.Length > 200 ? error[..200] + "…" : error);
                if (record.OpenedBy is { Length: > 0 } opener && State.Sessions.ContainsKey(opener))
                    _ = TypeIntoAsync(opener, GeminiTurnErrors.Report(record.Name ?? id, error));
                break;
        }
    }
}
