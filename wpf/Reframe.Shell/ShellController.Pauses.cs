using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What the windows show of the threads' pauses (<see cref="Pauses"/>), told when one begins, ends or gets its Continue, and
/// when a shown text gets old ("Resumed" after two minutes, a time without its day at midnight). No timer runs without either.</summary>
sealed partial class ShellController
{
    /// <summary>When each thread's Continue was typed in.</summary>
    readonly Dictionary<string, DateTimeOffset> resumedAt = [];
    /// <summary>The threads the last Continue has let go on, and when it did the last one.</summary>
    readonly HashSet<string> letGoOn = [];
    DateTimeOffset letGoOnAt;
    readonly HashSet<string> pausesChanged = [];
    internal DispatcherTimer? pauseTimer;

    public PauseDisplay? PauseOf(string sessionId) =>
        !State.Sessions.TryGetValue(sessionId, out var record) ? null
            : Pauses.Of(StatusOf(sessionId), record.PausedAt, record.PausedAt is not null && ContinueWaits(sessionId),
                resumedAt.TryGetValue(sessionId, out var at) ? at : null, DateTimeOffset.Now);

    /// <summary>Its pause and what it waits for, after the status that another thread is told of it: " (Paused since 04:13)", or nothing.</summary>
    string PauseNote(string sessionId) =>
        string.Join(", ", new[] { PauseOf(sessionId)?.Text, WaitOf(sessionId)?.Line(DateTimeOffset.Now) }.OfType<string>()) is { Length: > 0 } note ? $" ({note})" : "";

    /// <summary>Threads of one name, for the thread that has to say which it means: "[1a2b3c] (claude, running (Paused since 04:13)), ...".</summary>
    internal string Candidates(IEnumerable<SessionRecord> threads) =>
        string.Join(", ", threads.Select(t => $"[{t.Id[..Math.Min(6, t.Id.Length)]}] ({ToolProvider(t)}, {(Runs(t.Id) ? "running" : "ended")}{PauseNote(t.Id)})"));

    /// <summary>The top bar's counts, over all threads.</summary>
    public PauseSummary? PauseCounts()
    {
        string Name(string id)
        {
            var record = State.Sessions[id];
            return StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        }
        var paused = State.Sessions.Keys.Where(Paused).Select(id => (Name(id), PauseOf(id)!.State)).ToList();
        return Pauses.Summary(paused, LetGoOnShown ? [.. letGoOn.Where(State.Sessions.ContainsKey).Select(Name)] : []);
    }

    bool AnyContinues => State.Sessions.Keys.Any(id => Paused(id) && ContinueWaits(id));

    bool LetGoOnShown => letGoOn.Count > 0 && (DateTimeOffset.Now - letGoOnAt < Pauses.ResumedFor || AnyContinues);

    /// <summary>Continue was pressed: it is counted anew, unless one before it still goes on.</summary>
    void ContinuePressed()
    {
        if (!AnyContinues) letGoOn.Clear();
    }

    void LetGoOn(string sessionId)
    {
        letGoOn.Add(sessionId);
        letGoOnAt = DateTimeOffset.Now;
    }

    /// <summary>The thread's pause began or ended.</summary>
    /// <param name="continued">Continue ended it. It shows "Resumed" when that was typed in; one that has ended got nothing.</param>
    void PauseRecorded(string sessionId, bool paused, bool continued)
    {
        resumedAt.Remove(sessionId);
        letGoOn.Remove(sessionId);
        if (!paused && continued)
        {
            LetGoOn(sessionId);
            if (Runs(sessionId)) resumedAt[sessionId] = DateTimeOffset.Now;
        }
        PauseChanged(sessionId);
    }

    /// <summary>What is shown of its pause is another now. Thirty threads that change at once are drawn once.</summary>
    void PauseChanged(string sessionId)
    {
        if (pausesChanged.Add(sessionId) && pausesChanged.Count == 1) Ui.InvokeAsync(ShowPauses);
    }

    void ShowPauses()
    {
        List<string> changed = [.. pausesChanged];
        pausesChanged.Clear();
        foreach (var window in windows.Values) window.PausesChanged(changed);
        CaptureWindow?.PausesChanged(changed);
        if (Fixture is null) WriteThreadMap();
        SchedulePauses();
    }

    /// <summary>Sets the timer to when the next text gets old; without one it stops.</summary>
    void SchedulePauses()
    {
        pauseTimer?.Stop();
        var now = DateTimeOffset.Now;
        var ends = resumedAt.Values.Select(at => at + Pauses.ResumedFor - now).ToList();
        if (letGoOn.Count > 0 && !AnyContinues) ends.Add(letGoOnAt + Pauses.ResumedFor - now);
        if (State.Sessions.Keys.Any(Paused)) ends.Add(TimeSpan.FromDays(1) - now.LocalDateTime.TimeOfDay);
        if (ends.Count == 0) return;
        if (pauseTimer is null)
        {
            pauseTimer = new DispatcherTimer(DispatcherPriority.Background, Ui);
            pauseTimer.Tick += (_, _) => PausesGotOld();
        }
        var next = ends.Min();
        pauseTimer.Interval = (next > TimeSpan.Zero ? next : TimeSpan.Zero) + TimeSpan.FromSeconds(1);
        pauseTimer.Start();
    }

    /// <summary>Threads may have been removed (<see cref="Saved"/>): nothing of their pauses is kept, and the timer goes by the others.</summary>
    void ForgetRemovedPauses()
    {
        bool Gone(string id) => !State.Sessions.ContainsKey(id);
        foreach (var id in resumedAt.Keys.Where(Gone).ToList()) resumedAt.Remove(id);
        letGoOn.RemoveWhere(Gone);
        pausesChanged.RemoveWhere(Gone);
        if (pauseTimer is { IsEnabled: true }) SchedulePauses();
    }

    void PausesGotOld()
    {
        var now = DateTimeOffset.Now;
        foreach (var id in resumedAt.Where(r => now - r.Value >= Pauses.ResumedFor).Select(r => r.Key).ToList())
        {
            resumedAt.Remove(id);
            pausesChanged.Add(id);
        }
        if (!LetGoOnShown) letGoOn.Clear();
        pausesChanged.UnionWith(State.Sessions.Keys.Where(Paused));
        ShowPauses();
    }

    /// <summary>The chat view's Continue: for this thread what the top bar's does. False when nothing can be sent now.</summary>
    public bool ContinueThread(string sessionId)
    {
        var targets = BroadcastTargets(Broadcast.Continue, [sessionId]);
        if (targets.Count == 0) return false;
        _ = BroadcastAsync(Broadcast.Continue, Broadcast.ContinueText, targets);
        return true;
    }

    /// <summary>A capture's pause: only what is recorded of it, nothing is typed into the thread. Null: none.</summary>
    internal void SetCapturedPause(string sessionId, PauseState? pause, DateTimeOffset at)
    {
        foreach (var run in pendingRuns.Values.Where(r => r.Continues && r.Task.TargetThreadId == sessionId).ToList()) pendingRuns.Remove(run.Task.Id);
        State.Sessions[sessionId].PausedAt = pause is null or PauseState.Resumed ? null : at.ToUnixTimeMilliseconds();
        PauseRecorded(sessionId, pause is not (null or PauseState.Resumed), pause == PauseState.Resumed);
        if (pause != PauseState.Continuing) return;
        var waits = PendingRun.Of(new HeldMessage(sessionId, "", "", "Reframe", Broadcast.ContinueText, at.ToUnixTimeMilliseconds(), Continues: true), resume: false, [], at);
        pendingRuns[waits.Task.Id] = waits;
    }
}
