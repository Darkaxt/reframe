using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What each thread keeps running of its own: commands in the background, monitors, agents.</summary>
sealed partial class ShellController
{
    /// <summary>What the thread's own background work is now, the oldest first; empty when nothing runs. On the window's thread.</summary>
    public IReadOnlyList<RunningWork> RunningWorkOf(string sessionId) => [];

    /// <summary>The list of this thread (its id) is another one now. Raised on the window's thread.</summary>
    public event Action<string>? RunningWorkChanged;

    void RaiseRunningWork(string sessionId) => RunningWorkChanged?.Invoke(sessionId);
}
