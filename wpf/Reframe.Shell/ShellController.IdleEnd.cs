using System.Diagnostics;
using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>"End idle threads after": a thread that has finished working and stayed idle that long is ended in the host,
/// whoever started it and whatever it did last. Its tile stays (as when its Claude exits by itself), and Resume, a task's
/// run or a message that wakes it starts it again. "Close ended threads after" then closes the tile.</summary>
sealed partial class ShellController
{
    /// <summary>Minutes a new_chat run's thread stays idle after its run before it is ended (and then deleted).</summary>
    const int RunThreadIdle = 5;

    readonly IdleClock idleClock = new();

    /// <summary>The threads whose transcript is being read (<see cref="LookAsync"/>).</summary>
    readonly HashSet<string> looking = [];

    void EndIdle()
    {
        if (Quitting || Fixture is not null || !Writable) return;
        idleClock.Keep(Runs);
        foreach (var record in State.Sessions.Values.ToList())
            if (IdleTooLong(record) is not null && looking.Add(record.Id)) _ = LookAsync(record, HostSessions[record.Id]);
    }

    /// <summary>The minutes after which the thread is ended, when it has been idle that long (or for a time not known yet)
    /// and nothing needs it; else null.</summary>
    int? IdleTooLong(SessionRecord record)
    {
        var (id, now) = (record.Id, DateTimeOffset.Now);
        if (!Runs(id) || Synthetic.Contains(id) || clientMoving.Contains(id) || !HostSessions.ContainsKey(id)) return null;
        // A prompt that holds something, or is not known, keeps the thread only once its screen says so (LookAsync).
        if (InUse(id, record, promptAside: PromptOnScreen(id)) is not null || StillExpects(id, record))
        {
            idleClock.Used(id, now);
            return null;
        }
        // A new_chat run's own thread has nothing more to do after its run.
        var minutes = ScheduledTasks.IsRunThread(record, tasks) ? RunThreadIdle : State.Preferences.EndAfterRun;
        var wait = TimeSpan.FromMinutes(minutes);
        return minutes <= 0 || idleClock.IdleFor(id, now) < wait || InputGuard.LastUserKey(id) is { } key && now - key < wait ? null : minutes;
    }

    /// <summary>Reads what only the transcript tells before the thread is ended: when it was last used, when Reframe has not
    /// seen that itself, whether anything was said in it (else it could not be resumed), and whether it waits on a wake-up.
    /// One whose transcript cannot be read stays. Everything else is looked at again afterwards.</summary>
    async Task LookAsync(SessionRecord record, HostSession hosted)
    {
        var id = record.Id;
        try
        {
            var (used, wake) = await TranscriptNowAsync(record, hosted.Pid);
            if (Quitting || !Runs(id) || HostSessions.GetValueOrDefault(id)?.Instance != hosted.Instance) return;
            var now = DateTimeOffset.Now;
            if (wake is not null && WakeupOf(id) is null)
            {
                wakeups[id] = wake;
                WakeupsChanged(id);
                ScheduleWakeupExpiry();
            }
            if (used is { } at) idleClock.Start(id, at, now);
            else idleClock.Used(id, now);
            if (IdleTooLong(record) is not { } minutes) return;
            if (InputGuard.HasUnsent(id))
            {
                // Text, or a screen that does not tell: it stays, and is looked at again after as long once more.
                if (!await InputGuard.FreeIfEmptyAsync(id, PromptIsEmptyAsync, PromptSettled))
                {
                    idleClock.Used(id, DateTimeOffset.Now);
                    return;
                }
                TaskLog($"{id}: its prompt is empty on screen");
                if (Quitting || HostSessions.GetValueOrDefault(id)?.Instance != hosted.Instance || IdleTooLong(record) is null) return;
            }
            TaskLog($"ending {id}: idle for {minutes} min");
            // Kept in the state: a reload shows its card again instead of starting it.
            record.IdleEndedAt = Now();
            Save();
            // Disposed in the host (which then reports no exit); the shell takes it as one, so the tile keeps its card.
            EndInHost(id, hosted);
            Exited(id);
            foreach (var window in windows.Values) window.HostStatusChanged(id);
        }
        catch (Exception e)
        {
            TaskLog($"{id}: not ended: {e.Message}");
        }
        finally
        {
            looking.Remove(id);
        }
    }

    /// <summary>Why the thread's client must be left alone now; null when it is idle and nobody uses it. <paramref name="promptAside"/>:
    /// whatever its prompt holds, which the caller looks at itself. <paramref name="waitingAside"/>: also when messages wait for it that are not
    /// being typed in now, or its tile has the focus.</summary>
    string? InUse(string id, SessionRecord record, bool promptAside = false, bool waitingAside = false) =>
        StatusOf(id) is var status && status != "idle" ? status
        : startsPending.Contains(id) || AwaitsFirstPrompt(id) ? "starting"
        : InputGuard.UserOwns(id) && !(promptAside && InputGuard.HasUnsent(id)) || Drafts.Holds(id) ? "the user writes in it"
        // Being typed in right now (a goal, a model change, a broadcast), or waiting for its turn to be.
        : InputGuard.Queued(id) || JustTypedInto(id) || submitWaits.ContainsKey(id) || pendingRuns.Values.Any(r => r.Task.TargetThreadId == id && (r.Busy || !waitingAside)) ? "a message is going in"
        : HistoryBusy.Contains(record.ClaudeSessionId) ? "its history is being moved"
        : !waitingAside && windows.Values.Any(w => w.IsIn(id)) ? "the user is in its tile"
        : null;

    /// <summary>Idle, but something is still to come that only a running thread gets: its wake-up, the end of what it waits for, the Continue after a
    /// pause, or the report of a thread that is at work or goes on by itself (a thread that ended is given it only when it next starts).</summary>
    internal bool StillExpects(string id, SessionRecord record) =>
        WakeupOf(id) is not null || WaitOf(id) is not null || carriedWakeups.ContainsKey(id) || record.PausedAt is not null
        || State.Sessions.Values.Any(child => child.ReportWaits is { Count: > 0 } waits && child.Id != id && (Runs(child.Id) || WaitOf(child.Id) is not null)
            && waits.Any(w => (w.To ?? SidebarDrop.ShownParent(child, State.Sessions)) == id));

    /// <summary>When the thread was last at work as its transcript tells (its last write, or the start of its client when
    /// that is later: resumed, and nothing said since), and the wake-up it waits on. No time when nothing was said in it
    /// or its transcript cannot be read, in WSL also when its distribution does not answer.</summary>
    async Task<(DateTimeOffset? Used, Wakeup? Wake)> TranscriptNowAsync(SessionRecord record, int pid)
    {
        var (gemini, conversation) = (record.Launch.Provider == "gemini", record.ClaudeSessionId);
        var home = ClaudeRegistry.Home();
        if (!gemini && WslPaths.Parse(record.Cwd, WslShare) is { } where)
        {
            if (await WslHomeAsync(where.Distro) is not { } there) return (null, null);
            home = there;
        }
        return await WithTimeout(System.Threading.Tasks.Task.Run(() => Read()), (null, null));

        (DateTimeOffset?, Wakeup?) Read()
        {
            try
            {
                if ((gemini ? Antigravity.TranscriptFile(conversation) : ClaudeRegistry.TranscriptFile(home, conversation)) is not { } file) return (null, null);
                using (File.Open(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete)) { }
                DateTimeOffset used = File.GetLastWriteTimeUtc(file);
                using (var client = Process.GetProcessById(pid))
                    if (new DateTimeOffset(client.StartTime) is var started && started > used) used = started;
                return (used, gemini ? null : Wakeups.FromTranscript(file, DateTimeOffset.Now));
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception)
            {
                return (null, null);
            }
        }
    }

    /// <summary>A shown terminal was fitted to its tile: threads started from now on, in view or not, start at its size.</summary>
    public void TerminalFitted(TerminalSize size)
    {
        if (Fixture is not null || !Writable || !size.Usable || size == State.Preferences.Terminal) return;
        State.Preferences.Terminal = size;
        SaveSoon();
    }
}
