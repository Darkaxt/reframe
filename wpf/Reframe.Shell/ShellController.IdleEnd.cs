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

    void EndIdle()
    {
        if (Quitting || Fixture is not null || !Writable) return;
        idleClock.Keep(Runs);
        var now = DateTimeOffset.Now;
        foreach (var record in State.Sessions.Values.ToList())
        {
            var id = record.Id;
            if (!Runs(id) || Synthetic.Contains(id) || clientMoving.Contains(id) || !HostSessions.TryGetValue(id, out var hosted)) continue;
            if (InUse(id, record) is not null || StillExpects(id, record))
            {
                idleClock.Used(id, now);
                continue;
            }
            var key = InputGuard.LastUserKey(id);
            // A new_chat run's own thread has nothing more to do after its run.
            var minutes = ScheduledTasks.IsRunThread(record, tasks) ? RunThreadIdle : State.Preferences.EndAfterRun;
            var wait = TimeSpan.FromMinutes(minutes);
            if (minutes <= 0 || idleClock.IdleFor(id, () => LastUsed(record, hosted), now) < wait || key is { } at && now - at < wait) continue;
            // Nothing was said in it yet: it could not be resumed. (A WSL thread's transcript is not looked for.)
            if (WslPaths.Parse(record.Cwd, WslShare) is null && TranscriptOf(record) is null)
            {
                idleClock.Used(id, now);
                continue;
            }
            TaskLog($"ending {id}: idle for {minutes} min");
            // Disposed in the host (which then reports no exit); the shell takes it as one, so the tile keeps its card.
            EndInHost(id, hosted);
            Exited(id);
            foreach (var window in windows.Values) window.HostStatusChanged(id);
        }
    }

    /// <summary>Why the thread's client must be left alone now; null when it is idle and nobody uses it.</summary>
    string? InUse(string id, SessionRecord record) =>
        StatusOf(id) is var status && status != "idle" ? status
        : startsPending.Contains(id) || AwaitsFirstPrompt(id) ? "starting"
        : InputGuard.UserOwns(id) ? "the user writes in it"
        : JustTypedInto(id) || submitWaits.ContainsKey(id) || pendingRuns.Values.Any(r => r.Task.TargetThreadId == id) ? "a message is going in"
        : HistoryBusy.Contains(record.ClaudeSessionId) ? "its history is being moved"
        : windows.Values.Any(w => w.IsIn(id)) ? "the user is in its tile"
        : null;

    /// <summary>Idle, but something is still to come that only a running thread gets: its wake-up, the Continue after a
    /// pause, or the report of a thread at work (one that ended is given it only when it next starts).</summary>
    bool StillExpects(string id, SessionRecord record) =>
        WakeupOf(id) is not null || record.PausedAt is not null
        || State.Sessions.Values.Any(child => child.ReportWaits is { Count: > 0 } waits && child.Id != id && Runs(child.Id)
            && waits.Any(w => (w.To ?? SidebarDrop.ShownParent(child, State.Sessions)) == id));

    /// <summary>When a thread that ran before Reframe started was last at work: its transcript's last write, or the start
    /// of its client (resumed, and nothing said since).</summary>
    DateTimeOffset? LastUsed(SessionRecord record, HostSession hosted)
    {
        DateTimeOffset? used = null;
        try
        {
            if (TranscriptOf(record) is not { } file || !File.Exists(file)) return null;
            used = File.GetLastWriteTimeUtc(file);
            using var client = Process.GetProcessById(hosted.Pid);
            if (new DateTimeOffset(client.StartTime) is var started && started > used) used = started;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception)
        {
            return used;
        }
        return used;
    }

    /// <summary>A shown terminal was fitted to its tile: threads started from now on, in view or not, start at its size.</summary>
    public void TerminalFitted(TerminalSize size)
    {
        if (Fixture is not null || !Writable || !size.Usable || size == State.Preferences.Terminal) return;
        State.Preferences.Terminal = size;
        SaveSoon();
    }
}
