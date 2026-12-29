using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    readonly GeminiTurnErrors turnErrors = new();

    /// <summary>agy's Stop for a Gemini thread (its own conversation's: the host drops its subagents'): a turn that ended in
    /// an error has the thread go on once, and a second in a row tells the thread that opened it, which otherwise waits
    /// for a report that does not come. One refused for its provider's limit goes on after the reset (<see cref="LimitReachedAsync"/>).</summary>
    void GeminiStopped(JsonObject hook)
    {
        if (!Writable || (string?)hook["sessionId"] is not { Length: > 0 } id) return;
        if (!State.Sessions.TryGetValue(id, out var record) || record.Launch.Provider != "gemini") return;
        var error = (string?)hook["payload"]?["error"];
        // A turn ran: the one of the user, or of what Reframe typed in, also when it was too short to be seen working.
        if (userTurns.Worked(id, DateTimeOffset.Now)) UserSent(id);
        ClientTook(id, null);
        if (string.IsNullOrWhiteSpace(error)) WentOn(id);
        var brief = firstPrompts.GetValueOrDefault(id);
        switch (turnErrors.Stopped(id, error, DateTimeOffset.Now))
        {
            case GeminiTurnErrors.Action.Wait or GeminiTurnErrors.Action.NoTime:
                SuppressDoneNotice(id);
                _ = CloseLimitMenuAsync(id);
                _ = LimitReachedAsync(record, error!, brief, tell: true);
                break;
            case GeminiTurnErrors.Action.Again:
                SuppressDoneNotice(id);
                _ = CloseLimitMenuAsync(id);
                _ = LimitReachedAsync(record, error!, brief, tell: false);
                break;
            case GeminiTurnErrors.Action.SignIn:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on a sign-in error ({error}); telling {SidebarDrop.ShownParent(record, State.Sessions) ?? "the user"}");
                NotifyStoppedNow(id, $"Thread stopped on an error: {record.Name}", error!.Length > 200 ? error[..200] + "…" : error);
                if (SidebarDrop.ShownParent(record, State.Sessions) is { } signInOpener
                    && ClaimFailureNotice(record, signInOpener, error, isParent: true, lastTurn: null, () => GeminiTurnErrors.Report(record.Name ?? id, error!)) is { } signInNotice)
                    _ = TypeIntoAsync(signInOpener, signInNotice);
                break;
            case GeminiTurnErrors.Action.Retry:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error ({error}); having it continue");
                _ = RetryAsync(record, error!, brief);
                break;
            case GeminiTurnErrors.Action.Report:
                System.Diagnostics.Trace.WriteLine($"threads: \"{record.Name}\" stopped on an error again ({error}); telling {SidebarDrop.ShownParent(record, State.Sessions) ?? "the user"}");
                NotifyStoppedNow(id, $"Thread stopped on an error: {record.Name}", error!.Length > 200 ? error[..200] + "…" : error);
                if (SidebarDrop.ShownParent(record, State.Sessions) is { } opener
                    && ClaimFailureNotice(record, opener, error, isParent: true, lastTurn: null, () => GeminiTurnErrors.Report(record.Name ?? id, error!)) is { } reportNotice)
                    _ = TypeIntoAsync(opener, reportNotice);
                break;
        }
        // Its starting turn, too short to be seen working.
        if (brief is { Started: true, SeenBusy: false, Giving: false } && StatusOf(id) != "busy")
        {
            brief.SeenBusy = true;
            FirstPromptStatusChanged(id);
        }
    }

    /// <summary>Has the thread go on after an error, unless its brief still comes, its user sent something else meanwhile, or something tells
    /// it to go on already.</summary>
    async Task RetryAsync(SessionRecord record, string error, FirstBrief? brief)
    {
        var turn = userTurns.Count(record.Id);
        if (brief is not null && !await brief.NeedsGoOnAsync() || userTurns.Count(record.Id) != turn || Quitting || !Runs(record.Id) || GoOnWaits(record.Id)) return;
        await AdvanceAsync(WakeRun(GeminiTurnErrors.RetryNow(record.Id, StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd), error, DateTimeOffset.Now), resume: false));
    }
}
