using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What each thread keeps running of its own: commands in the background, monitors, agents. The host reads it from what the
/// thread's client says and tells every change; nothing is asked for again here. An older host tells nothing.</summary>
sealed partial class ShellController
{
    readonly Dictionary<string, IReadOnlyList<RunningWork>> runningWork = [];
    /// <summary>Hosts whose lists could not be read yet.</summary>
    readonly List<HostServices> unreadRunning = [];

    /// <summary>What the thread's own background work is now, the oldest first; empty when nothing runs. On the window's thread.</summary>
    public IReadOnlyList<RunningWork> RunningWorkOf(string sessionId) => ToldRunning(sessionId) ?? [];

    /// <summary>The list of this thread (its id) is another one now. Raised on the window's thread.</summary>
    public event Action<string>? RunningWorkChanged;

    /// <summary>The same list, but null when nothing told of the thread's work yet.</summary>
    IReadOnlyList<RunningWork>? ToldRunning(string sessionId) =>
        Fixture is not null ? Fixture.Work.GetValueOrDefault(sessionId) : Runs(sessionId) ? runningWork.GetValueOrDefault(sessionId) : null;

    async Task FollowRunningAsync(HostServices services)
    {
        services.RunningChanged += (id, work) => Ui.InvokeAsync(() => TakeRunning(id, work));
        await ReadRunningAsync(services);
    }

    async Task ReadRunningAsync(HostServices services)
    {
        try
        {
            foreach (var (id, work) in await services.RunningAsync()) TakeRunning(id, work);
        }
        catch (Exception e) when (e is HostServiceException or IOException or ObjectDisposedException)
        {
            TaskLog($"what the threads keep running could not be read: {e.Message}");
            unreadRunning.Add(services);
        }
    }

    /// <summary>Asked while a thread's work is still named from the process table.</summary>
    async Task AskRunningAgainAsync()
    {
        var again = unreadRunning.ToList();
        unreadRunning.Clear();
        foreach (var services in again.Where(s => s == Services || olderHostServices.ContainsValue(s))) await ReadRunningAsync(services);
    }

    void TakeRunning(string sessionId, IReadOnlyList<RunningWork> work)
    {
        runningWork[sessionId] = work;
        if (work.Count > 0) backgroundWork.Remove(sessionId);
        RunningWorkChanged?.Invoke(sessionId);
        if (StatusOf(sessionId) != "background") return;
        foreach (var window in windows.Values) window.BackgroundWorkChanged([sessionId]);
        // Something else goes on when the list is empty: the process table names it.
        ScheduleBackground(work.Count > 0 ? BackgroundEvery : BackgroundSoon);
    }

    /// <summary>The thread's host is gone, and its work with it.</summary>
    void RunningEnded(string sessionId)
    {
        if (runningWork.Remove(sessionId)) RunningWorkChanged?.Invoke(sessionId);
    }
}
