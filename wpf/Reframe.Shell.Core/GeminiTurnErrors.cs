namespace Reframe.Shell.Core;

/// <summary>A Gemini thread's turn that ended in an error (agy's Stop hook with an error, such as a model call Google's
/// server refused with 404): agy then waits at its prompt, and nothing tells whoever waits for the thread. The first such
/// error has the thread go on; a second in a row (no clean Stop between) goes to the thread that opened it.</summary>
public sealed class GeminiTurnErrors
{
    readonly Dictionary<string, int> streak = new(StringComparer.Ordinal);

    public enum Action { None, Retry, Report }

    /// <summary>What to do after the thread's Stop: <paramref name="error"/> is null or empty for a turn that ended well.</summary>
    public Action Stopped(string sessionId, string? error)
    {
        if (string.IsNullOrWhiteSpace(error))
        {
            streak.Remove(sessionId);
            return Action.None;
        }
        var count = streak[sessionId] = streak.GetValueOrDefault(sessionId) + 1;
        return count switch { 1 => Action.Retry, 2 => Action.Report, _ => Action.None };
    }

    static string Short(string error) => error.Length > 400 ? error[..400] + "…" : error;

    public static string Retry(string error) =>
        $"[Reframe: your last turn ended in an error from the model's server ({Short(error)}). Nothing was lost: continue the task from where it stopped.]";

    public static string Report(string threadName, string error) =>
        $"[Reframe: the Gemini thread \"{threadName}\" you opened stopped twice in a row on an error from the model's server ({Short(error)}); "
        + "Reframe had it continue once already. It waits at its prompt and will not report on its own. Tell it to go on with message_thread, "
        + "give the work to another thread, or close it.]";
}
