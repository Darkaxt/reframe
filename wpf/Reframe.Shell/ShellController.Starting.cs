using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Whether a thread whose start was asked for runs: its card, its task and the thread that asked for it tell the same (#1025).</summary>
sealed partial class ShellController
{
    /// <summary>What <see cref="CreateSessionAsync"/> says of a thread that was made, and whose start did not reach the host: its tile shows why.</summary>
    public const string NotStartedError = "notStarted";

    /// <summary>The start did not reach the host: nothing runs, and nothing will tell of it.</summary>
    void StartNotSent(SessionRecord record)
    {
        Log($"session could not start: {record.Id} the connection to the host broke");
        startErrors[record.Id] = "hostCrashed";
        HostSessions.Remove(record.Id);
        HostStatus.Remove(record.Id);
        Spawned(record.Id, false);
        SessionChanged(record.Id);
    }

    TaskCompletionSource<bool> AwaitSpawn(string id) => spawnWaits[id] = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);

    /// <summary>What the host says of its process; null when it has not told after half a minute.</summary>
    async Task<bool?> ProcessRunsAsync(string id, TaskCompletionSource<bool> wait)
    {
        await System.Threading.Tasks.Task.WhenAny(wait.Task, System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(30)));
        if (spawnWaits.GetValueOrDefault(id) == wait) spawnWaits.Remove(id);
        return wait.Task.IsCompletedSuccessfully ? wait.Task.Result : null;
    }

    /// <summary>The thread that asked for a new one is told when that does not start, or when it is not known whether it did; its first turn is watched
    /// otherwise.</summary>
    async Task TellIfNotStartedAsync(string openerId, NewSessionRequest request, string id, TaskCompletionSource<bool> wait, bool sent)
    {
        var (given, confirmed, why) = ChildHandoff.Started(sent, sent ? await ProcessRunsAsync(id, wait) : false, Connection is { IsOpen: true });
        if (confirmed || !State.Sessions.ContainsKey(openerId)) return;
        System.Diagnostics.Trace.WriteLine($"threads: \"{request.Name}\" for {openerId} {(given ? "is not known to run" : "did not start")}: {why}");
        var worker = request.Role == "worker";
        await TypeIntoAsync(openerId, given ? ThreadLimits.NotConfirmed(worker, request.Name, why) : ThreadLimits.NotStarted(worker, request.Name, why));
    }
}
