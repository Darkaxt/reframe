using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Notices of threads that are done or need the user.</summary>
sealed partial class ShellController
{
    DoneNotices? doneNotices;

    /// <summary>A question is shown at once; that a thread is done when it has not gone on after <see cref="ReportGrace"/>, as with
    /// its report.</summary>
    void NoticeStatusChanged(SessionStatus changed)
    {
        doneNotices ??= new(() => Task.Delay(ReportGrace), id => Notify(id, "done"));
        _ = doneNotices.ToldAsync(changed, () => NoticeOf(changed.SessionId, "done").Decision.Toast);
        if (changed.Notify == "waiting") Notify(changed.SessionId, "waiting");
    }

    (Core.WindowState? Owner, Notifications.Decision Decision) NoticeOf(string sessionId, string kind)
    {
        var owner = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, sessionId));
        var attentive = owner is not null && windows.TryGetValue(owner.Id, out var shown) && shown.Attentive;
        var disabled = !string.IsNullOrEmpty(Environment.GetEnvironmentVariable(Notifications.DisableVariable));
        var decision = Notifications.Decide(State, sessionId, kind, attentive, disabled);
        if (!decision.Toast) System.Diagnostics.Trace.WriteLine($"notification skipped: {sessionId} {kind} ({decision.Skipped})");
        return (owner, decision);
    }

    /// <summary>notify: a session is done or needs the user. A toast unless the user looks at its tile; waiting where
    /// nobody looks, its window's taskbar button flashes too.</summary>
    void Notify(string sessionId, string kind)
    {
        if (Fixture is not null) return;
        var (owner, decision) = NoticeOf(sessionId, kind);
        if (decision.Flash && owner is not null) windows.GetValueOrDefault(owner.Id)?.Flash();
        if (!decision.Toast) return;
        var record = State.Sessions[sessionId];
        var (title, body) = Notifications.ToastText(kind, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), TurnFailureOf(sessionId)?.Text);
        toasts?.Show(sessionId, title, body);
    }
}
