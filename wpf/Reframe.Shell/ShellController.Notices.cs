using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Notices of threads that are done or need the user.</summary>
sealed partial class ShellController
{
    DoneNotices? doneNotices;
    DoneNotices DoneNotices => doneNotices ??= new(() => Task.Delay(ReportGrace), id => Notify(id, "done"));

    /// <summary>A question is shown at once; that a thread is done when it has not gone on after <see cref="ReportGrace"/>, as with
    /// its report.</summary>
    void NoticeStatusChanged(SessionStatus changed)
    {
        _ = DoneNotices.ToldAsync(changed, () => NoticeOf(changed.SessionId, "done").Decision.Toast);
        if (changed.Notify == "waiting") Notify(changed.SessionId, "waiting");
    }

    /// <summary>Shows a single immediate failure toast for a stopped thread using the same notification decision and
    /// deduplication state as <see cref="DoneNotices"/> (#998).</summary>
    void NotifyStoppedNow(string sessionId, string title, string body)
    {
        if (Fixture is not null) return;
        DoneNotices.ShowNow(sessionId, TurnFailureOf(sessionId)?.At, () => NoticeOf(sessionId, "done").Decision.Toast, () =>
        {
            var (owner, decision) = NoticeOf(sessionId, "done");
            if (decision.Flash && owner is not null) windows.GetValueOrDefault(owner.Id)?.Flash();
            if (decision.Toast) toasts?.Show(sessionId, title, body);
        });
    }

    /// <summary>Marks <paramref name="sessionId"/>'s current stop as already notified (e.g. a usage limit toast) so
    /// <see cref="DoneNotices"/> does not show a second toast after <see cref="ReportGrace"/>.</summary>
    void SuppressDoneNotice(string sessionId) => DoneNotices.Suppress(sessionId, TurnFailureOf(sessionId)?.At);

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
