using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The weekly Temp cleanup round (<see cref="TempCleanup"/>): due at a tick (Settings' "Weekly Temp cleanup"),
/// or asked for from the Disk pane. The threads are woken one at a time like a message_thread wake-up (an ended one is
/// resumed and ends again after its run), each after the one before has stopped, so a round never starts a crowd.</summary>
sealed partial class ShellController
{
    /// <summary>What the Disk pane, the cleanup round and the weekly sizes read (on the UI thread; the reading runs off it).</summary>
    public LedgerPlaces LedgerPlaces() => Core.LedgerPlaces.Of(App.ProfileDir, State.Preferences.LedgerFolders);

    public List<DiskThreadInfo> DiskThreads() => [.. State.Sessions.Values
        .Select(s => new DiskThreadInfo(s.Id, s.ClaudeSessionId, StateValues.SessionLabel(s.Name, s.ClaudeName, s.Cwd), s.Lifecycle, s.Launch.Provider, s.Cwd))];

    /// <summary>Tells the host which folders were added to the ledger's roots.</summary>
    public void WriteLedgerRoots()
    {
        if (Fixture is not null || !Writable) return;
        try
        {
            LedgerRoots.Write(HostFiles.HostDir(App.ProfileDir), State.Preferences.LedgerFolders);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"ledger roots not written: {e.Message}");
        }
    }

    /// <summary>When to look again whether the ledger's weekly sizes are due.</summary>
    DateTimeOffset nextSizes;

    /// <summary>Takes the ledger's sizes once a week (<see cref="FolderSizes"/>), whether or not threads are asked to tidy up.</summary>
    async Task TickSizesAsync(DateTimeOffset now)
    {
        if (now < nextSizes || Fixture is not null || !Writable) return;
        nextSizes = now + TimeSpan.FromHours(1);
        var (places, threads) = (LedgerPlaces(), DiskThreads());
        try
        {
            await System.Threading.Tasks.Task.Run(() =>
            {
                if (FolderSizes.Due(FolderSizes.Load(places.Sizes), now)) FolderSizes.Add(places.Sizes, FolderLedger.Read(places, threads, now, FolderIndex.Installed()), now);
            });
        }
        catch (Exception e)
        {
            // A tick started it: nothing may escape into the dispatcher.
            TaskLog($"folder sizes not taken: {e.GetType().Name}: {e.Message}");
        }
    }

    /// <summary>How long one thread may take before the round goes on to the next.</summary>
    static readonly TimeSpan CleanupTurnLimit = TimeSpan.FromMinutes(45);

    static string CleanupFile => Path.Combine(App.ProfileDir, "weekly-cleanup.txt");

    public bool CleanupRunning { get; private set; }

    void TickCleanup(DateTimeOffset now)
    {
        _ = TickSizesAsync(now);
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
            var threads = State.Sessions.Keys.ToHashSet(StringComparer.Ordinal);
            var manager = State.Preferences.ManagerThread is { } m && threads.Contains(m) ? m : null;
            var (places, all, at) = (LedgerPlaces(), DiskThreads(), DateTimeOffset.Now);
            var round = await System.Threading.Tasks.Task.Run(() =>
                TempCleanup.Round(FolderLedger.Read(places, all, at, FolderIndex.Installed(), FolderReleases.Published), threads, manager, at));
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
