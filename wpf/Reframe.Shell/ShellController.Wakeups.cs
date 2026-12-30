using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Threads waiting on a wake-up they scheduled (<see cref="Wakeups"/>): read off the UI thread from the
/// transcript's tail when a Claude Code or ChatGPT thread becomes idle, or waits for its background work, dropped when it is neither any more; shown as
/// the display status "scheduled" (<see cref="DisplayStatusOf"/>) until the time passes. The shell's own decisions keep
/// using <see cref="StatusOf"/>: a scheduled thread takes prompts.</summary>
sealed partial class ShellController
{
    readonly Dictionary<string, Wakeup> wakeups = [];
    DispatcherTimer? wakeupTimer;

    /// <summary>The status to show: "scheduled" for a thread at its prompt with a wake-up ahead or a wait (<see cref="WaitOf"/>), else <see cref="StatusOf"/>.</summary>
    public string DisplayStatusOf(string sessionId)
    {
        var status = StatusOf(sessionId);
        return AtPrompt(status) && (WaitOf(sessionId) is not null || Ahead(sessionId) is not null) ? "scheduled" : status;
    }

    public Wakeup? WakeupOf(string sessionId) => AtPrompt(StatusOf(sessionId)) ? Ahead(sessionId) : null;

    Wakeup? Ahead(string sessionId) => wakeups.TryGetValue(sessionId, out var wake) && wake.At > DateTimeOffset.Now ? wake : null;

    /// <summary>Its turn is over, also when work of its own goes on.</summary>
    static bool AtPrompt(string status) => status is "idle" or "background";

    void WakeupStatusChanged(string sessionId)
    {
        if (!AtPrompt(StatusOf(sessionId)))
        {
            wakeups.Remove(sessionId);
            return;
        }
        if (Fixture is not null || !State.Sessions.TryGetValue(sessionId, out var record) || record.Launch.Provider == "gemini") return;
        var claudeId = record.ClaudeSessionId;
        _ = ReadWakeupAsync(sessionId, claudeId);
    }

    async Task ReadWakeupAsync(string sessionId, string claudeSessionId)
    {
        Wakeup? wake;
        try
        {
            wake = await System.Threading.Tasks.Task.Run(() => FindTranscript(claudeSessionId) is { } file ? Wakeups.FromTranscript(file, DateTimeOffset.Now) : null);
        }
        catch (Exception e)
        {
            TaskLog($"{sessionId}: wake-up not read: {e.Message}");
            return;
        }
        // Still at its prompt (one may have come meanwhile).
        if (!AtPrompt(StatusOf(sessionId))) return;
        var had = wakeups.Remove(sessionId);
        if (wake is not null) wakeups[sessionId] = wake;
        if (!had && wake is null) return;
        WakeupsChanged(sessionId);
        ScheduleWakeupExpiry();
    }

    /// <summary>A wake-up's time passed without it starting a turn (the thread may have been ended meanwhile): it shows
    /// as idle again.</summary>
    void ScheduleWakeupExpiry()
    {
        var now = DateTimeOffset.Now;
        if (wakeups.Count == 0)
        {
            wakeupTimer?.Stop();
            return;
        }
        var next = wakeups.Values.Min(w => w.At);
        wakeupTimer ??= new DispatcherTimer(DispatcherPriority.Background, Ui);
        wakeupTimer.Stop();
        wakeupTimer.Interval = next > now ? next - now + TimeSpan.FromSeconds(1) : TimeSpan.FromSeconds(1);
        wakeupTimer.Tick -= WakeupTimerTick;
        wakeupTimer.Tick += WakeupTimerTick;
        wakeupTimer.Start();
    }

    void WakeupTimerTick(object? sender, EventArgs e)
    {
        wakeupTimer?.Stop();
        var now = DateTimeOffset.Now;
        foreach (var id in wakeups.Where(w => w.Value.At <= now).Select(w => w.Key).ToList())
        {
            wakeups.Remove(id);
            WakeupsChanged(id);
        }
        ScheduleWakeupExpiry();
    }

    void WakeupsChanged(string sessionId)
    {
        foreach (var window in windows.Values) window.HostStatusChanged(sessionId);
        RefreshTray();
    }
}
