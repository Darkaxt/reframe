using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The weekly Temp cleanup round (<see cref="TempCleanup"/>): due at a tick (Settings' "Weekly Temp cleanup"),
/// or asked for from the Disk pane. The threads are woken one at a time like a message_thread wake-up (an ended one is
/// resumed and ends again after its run), each after the one before has stopped, so a round never starts a crowd.</summary>
sealed partial class ShellController
{
    /// <summary>How long one thread may take before the round goes on to the next.</summary>
    static readonly TimeSpan CleanupTurnLimit = TimeSpan.FromMinutes(45);

    static string CleanupFile => Path.Combine(App.ProfileDir, "weekly-cleanup.txt");

    public bool CleanupRunning { get; private set; }

    void TickCleanup(DateTimeOffset now)
    {
        if (CleanupRunning || Fixture is not null || !Writable || !State.Preferences.WeeklyCleanup) return;
        if (TempCleanup.Due(CleanupFile, now)) _ = CleanupRoundAsync();
    }

    public async Task CleanupRoundAsync()
    {
        if (CleanupRunning || Fixture is not null || !Writable) return;
        CleanupRunning = true;
        try
        {
            TempCleanup.Ran(CleanupFile, DateTimeOffset.Now);
            var store = Path.Combine(HostFiles.HostDir(App.ProfileDir), "scratch-owners.json");
            var threads = State.Sessions.Keys.ToHashSet(StringComparer.Ordinal);
            var manager = State.Preferences.ManagerThread is { } m && threads.Contains(m) ? m : null;
            var round = await System.Threading.Tasks.Task.Run(() => TempCleanup.Round(store, threads, manager, DateTimeOffset.Now));
            TaskLog($"cleanup: {round.Count} thread(s) to ask");
            foreach (var (id, text) in round)
            {
                if (Quitting) return;
                if (!State.Sessions.TryGetValue(id, out var record)) continue;
                // A paused thread is not asked (its turn would wait for Continue, holding up the round): next round.
                if (record.PausedAt is not null)
                {
                    TaskLog($"cleanup: {id} is paused; not asked this round");
                    continue;
                }
                var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
                var run = WakeRun(new HeldMessage(id, name, "", "Reframe", text, DateTimeOffset.Now.ToUnixTimeMilliseconds()), resume: true);
                TaskLog($"cleanup: asks {id}");
                var started = DateTimeOffset.Now;
                await AdvanceAsync(run);
                // Delivered (or given up) first; then the thread's turn, until it has stopped.
                var paused = false;
                while (pendingRuns.ContainsKey(run.Task.Id) && !Quitting && DateTimeOffset.Now - started < CleanupTurnLimit)
                {
                    // Paused before it was asked: not asked this round (it would wait for Continue, holding up the round).
                    if (Paused(id) && !run.Busy && pendingRuns.TryGetValue(run.Task.Id, out var still) && still == run)
                    {
                        pendingRuns.Remove(run.Task.Id);
                        TaskLog($"cleanup: {id} was paused before it was asked; not asked this round");
                        paused = true;
                        break;
                    }
                    await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(30));
                }
                if (paused) continue;
                await System.Threading.Tasks.Task.Delay(TimeSpan.FromMinutes(1));
                while (Runs(id) && !Stopped(StatusOf(id)) && !Quitting && DateTimeOffset.Now - started < CleanupTurnLimit)
                    await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(30));
            }
            TaskLog("cleanup: round done");
        }
        catch (Exception e)
        {
            // A tick started it: nothing may escape into the dispatcher.
            TaskLog($"cleanup failed: {e.GetType().Name}: {e.Message}");
        }
        finally
        {
            CleanupRunning = false;
        }
    }
}
