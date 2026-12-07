using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Reframe's messages typed into threads are taken out of Claude Code's prompt history
/// (<see cref="PromptHistory"/>) a little after each one, and once after Reframe starts, so the prompt's arrows never
/// bring one back as if it were new.</summary>
sealed partial class ShellController
{
    /// <summary>Long enough for Claude Code to have written the message to its history.</summary>
    static readonly TimeSpan HistoryAfter = TimeSpan.FromSeconds(15);

    DateTimeOffset? historyPruneAt = DateTimeOffset.Now + TimeSpan.FromMinutes(1);
    volatile bool historyPruning;

    /// <summary>A message of Reframe's went into a thread: its history entry goes a little later.</summary>
    void PruneHistorySoon() => historyPruneAt = DateTimeOffset.Now + HistoryAfter;

    void TickPromptHistory(DateTimeOffset now)
    {
        if (historyPruning || Fixture is not null || !Writable || historyPruneAt is not { } at || now < at) return;
        historyPruneAt = null;
        historyPruning = true;
        var file = Path.Combine(ClaudeRegistry.Home(), PromptHistory.FileName);
        _ = System.Threading.Tasks.Task.Run(() =>
        {
            try
            {
                var removed = PromptHistory.Prune(file);
                if (removed > 0) System.Diagnostics.Trace.WriteLine($"history: took {removed} of Reframe's messages out of Claude Code's prompt history");
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // Claude Code had it open or wrote to it: tried again with the next message.
                System.Diagnostics.Trace.WriteLine($"history: {e.Message}");
            }
            finally
            {
                historyPruning = false;
            }
        });
    }
}
