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

    /// <summary>What its task is told once the start was handed to the connection (#1025). Whatever it is, the run is not given a second time. Confirmed
    /// only by the host's word that its process runs: without it the start was sent, and that is all that is known (#1026).</summary>
    /// <param name="sent">The connection took it.</param>
    /// <param name="runs">What the host said of its process; null: nothing yet.</param>
    /// <param name="open">The host can still tell.</param>
    public static (bool Given, bool Confirmed, string Result) Started(bool sent, bool? runs, bool open) =>
        !sent ? (false, false, "the connection to the host broke as its thread was started")
        : runs == false ? (false, false, "the host could not start its thread's process")
        : runs == true ? (true, true, "started a new thread")
        : (true, false, $"its thread's start was sent, but it is not confirmed: {(open ? "the host has not told whether it runs" : "the connection to the host broke before the host told whether it runs")}");

    /// <summary>For a run whose thread was on its way as Reframe stopped.</summary>
    public const string Stopped = "its thread was being started as Reframe stopped";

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
