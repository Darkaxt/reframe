using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What "background" threads run (their claude ended its turn, work of its own goes on), as the client tells it
/// (ShellController.Running). For a client that says nothing, or lists nothing (a server a command left behind), the process table names the work, off the UI thread: 2 s after
/// the thread becomes so and then every 20 s, when the texts' minutes tick too. Nothing runs while no thread is background.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan BackgroundEvery = TimeSpan.FromSeconds(20);
    static readonly TimeSpan BackgroundSoon = TimeSpan.FromSeconds(2);
    readonly Dictionary<string, (string Label, DateTime Since)> backgroundWork = [];
    DispatcherTimer? backgroundTimer;
    bool readingBackground;

    /// <summary>The background work's label and start time (UTC) for a background thread, or null.</summary>
    public (string Label, DateTime Since)? BackgroundWorkOf(string sessionId) =>
        StatusOf(sessionId) == "background" && backgroundWork.TryGetValue(sessionId, out var work) ? work : null;

    /// <summary>The tile's and row's text for a background thread ("Background: python x.py · 14 min") and its full
    /// label, or null; first of all the error its last turn ended in, then what it waits for, beside work of its own that goes on.</summary>
    public (string Text, string Label)? BackgroundTextOf(string sessionId)
    {
        var waits = AtPrompt(StatusOf(sessionId)) || StatusOf(sessionId) == "ended" ? WaitOf(sessionId)?.Line(DateTimeOffset.Now) : null;
        if (TurnFailureOf(sessionId) is { } failed) return waits is null ? (failed.Line, failed.Line) : ($"{failed.Line} · {waits}", $"{failed.Line}\n{waits}");
        var work = RunsBehind(sessionId);
        if (waits is not null) return work is { } own ? ($"{waits} · {own.Text}", $"{waits}\n{own.Label}") : (waits, waits);
        // A thread waiting on the wake-up it scheduled (ShellController.Wakeups) shows when it wakes.
        if (WakeupOf(sessionId) is { } wake)
        {
            var text = Wakeups.Text(wake, DateTimeOffset.Now);
            return (text, text);
        }
        return work;
    }

    (string Text, string Label)? RunsBehind(string sessionId)
    {
        if (StatusOf(sessionId) != "background") return null;
        if (ToldRunning(sessionId) is { Count: > 0 } told)
            return (BackgroundWork.Text(RunningWork.Label(told), told[0].Since.UtcDateTime, DateTime.UtcNow), string.Join("\n", told.Select(w => w.Name)));
        return backgroundWork.TryGetValue(sessionId, out var work) ? (BackgroundWork.Text(work.Label, work.Since, DateTime.UtcNow), work.Label) : null;
    }

    /// <summary>A session's status changed: a new background thread is read soon; one that left it loses its label.</summary>
    void BackgroundStatusChanged(string sessionId)
    {
        if (StatusOf(sessionId) == "background")
        {
            if (!backgroundWork.ContainsKey(sessionId)) ScheduleBackground(BackgroundSoon);
        }
        else backgroundWork.Remove(sessionId);
    }

    void ScheduleBackground(TimeSpan after)
    {
        backgroundTimer ??= new DispatcherTimer(DispatcherPriority.Background, Ui);
        backgroundTimer.Stop();
        backgroundTimer.Tick -= BackgroundTick;
        backgroundTimer.Tick += BackgroundTick;
        backgroundTimer.Interval = after;
        backgroundTimer.Start();
    }

    async void BackgroundTick(object? sender, EventArgs e)
    {
        backgroundTimer?.Stop();
        if (readingBackground) return;
        var pids = new Dictionary<string, int>();
        foreach (var (id, record) in State.Sessions)
            if (record.Pid is double pid && pid > 0 && StatusOf(id) == "background" && ToldRunning(id) is not { Count: > 0 }) pids[id] = (int)pid;
        if (pids.Count == 0) backgroundWork.Clear();
        var told = State.Sessions.Keys.Where(id => StatusOf(id) == "background" && ToldRunning(id) is { Count: > 0 }).ToList();
        if (told.Count > 0) foreach (var window in windows.Values) window.BackgroundWorkChanged(told);
        if (pids.Count == 0)
        {
            if (told.Count > 0) ScheduleBackground(BackgroundEvery);
            return;
        }
        readingBackground = true;
        Dictionary<int, (string Label, DateTime Since)> read;
        try { read = await Task.Run(() => BackgroundWatch.Describe(pids.Values.Distinct().ToList())); }
        catch { read = []; }
        finally { readingBackground = false; }
        await Ui.InvokeAsync(() =>
        {
            var shown = new List<string>();
            foreach (var (id, pid) in pids)
            {
                var had = backgroundWork.ContainsKey(id);
                if (StatusOf(id) == "background" && read.TryGetValue(pid, out var work)) backgroundWork[id] = work;
                else backgroundWork.Remove(id);
                // The minutes tick too: every read refreshes what shows a label.
                if (had ||backgroundWork.ContainsKey(id)) shown.Add(id);
            }
            if (shown.Count > 0) foreach (var window in windows.Values) window.BackgroundWorkChanged(shown);
            foreach (var id in backgroundWork.Keys.Where(id => !pids.ContainsKey(id)).ToList()) backgroundWork.Remove(id);
            if (State.Sessions.Keys.Any(id => StatusOf(id) == "background")) ScheduleBackground(BackgroundEvery);
        }, DispatcherPriority.Background);
        await AskRunningAgainAsync();
    }
}
