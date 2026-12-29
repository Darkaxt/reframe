namespace Reframe.Shell.Core;

/// <summary>What becomes of a task's run that opens a thread of its own, asked before its start is prepared and again right before that start is sent,
/// with no wait between that answer and it (#1014).</summary>
/// <param name="Why">For the log, or for the task's result.</param>
public readonly record struct ChildHandoff(ChildHandoff.Step Next, string Why = "")
{
    /// <summary>Go: its thread starts now. Wait: the run stays in the queue. Drop: nothing is done for it any more. Fail: it is told that it did not run.</summary>
    public enum Step { Go, Wait, Drop, Fail }

    /// <param name="live"><see cref="PendingRun.IsLive"/>.</param>
    /// <param name="parent">Whether the task's thread is there.</param>
    /// <param name="stops">Reframe stops, or the host is not there.</param>
    /// <param name="signedOut">That the provider takes nothing without a sign-in, in words.</param>
    /// <param name="limited">Until when the provider takes nothing.</param>
    public static ChildHandoff Ask(bool live, bool parent, bool stops, bool paused, string? signedOut, DateTimeOffset? limited) =>
        !live ? new(Step.Drop, "its task was deleted or moved")
        : !parent ? new(Step.Fail, "its thread is not in Reframe any more")
        : stops ? new(Step.Wait, "Reframe stops")
        : paused ? new(Step.Wait, "its thread is paused")
        : signedOut is not null ? new(Step.Wait, signedOut)
        : limited is { } until ? new(Step.Wait, $"its provider takes nothing before {until.LocalDateTime:ddd HH:mm}")
        : new(Step.Go);

    /// <summary>Removes what was written for a thread that is not started after all: each file whose name starts with its id, or the folder with such a
    /// name that the file is in. A file that does not carry its id can be another thread's and stays.</summary>
    /// <param name="paths">Files, or folders of its own.</param>
    public static void Discard(string id, IEnumerable<string?> paths)
    {
        foreach (var path in paths.OfType<string>())
            try
            {
                var own = path;
                while (own is { Length: > 0 } && !Path.GetFileName(own).StartsWith(id, StringComparison.OrdinalIgnoreCase)) own = Path.GetDirectoryName(own);
                if (own is not { Length: > 0 }) continue;
                if (Directory.Exists(own)) Directory.Delete(own, recursive: true);
                else if (File.Exists(own)) File.Delete(own);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // The hourly clean-up of such files takes it.
            }
    }
}
