using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    /// <summary>Whether a run that opens a thread of its own may start it now, as everything is at this moment.</summary>
    ChildHandoff HandoffOf(PendingRun run)
    {
        var id = run.Task.TargetThreadId;
        var parent = State.Sessions.GetValueOrDefault(id);
        return ChildHandoff.Ask(StillWanted(run), parent is not null, Quitting || Connection is not { IsOpen: true, IsObserver: false }, Paused(id),
            parent is not null && SignInBlocks(parent) ? "its provider is not signed in, or does not answer" : null, parent is null ? null : LimitHolds(id));
    }

    /// <summary>No thread is started for the run now: it waits, is dropped, or its task is told.</summary>
    void NotStarted(PendingRun run, ChildHandoff no)
    {
        if (no.Next == ChildHandoff.Step.Fail)
        {
            Finish(run, false, no.Why);
            return;
        }
        if (no.Next == ChildHandoff.Step.Drop) Forget(run);
        if (run.WaitedFor != no.Why) TaskLog($"{run.Task.Id}: no new thread now: {no.Why}");
        run.WaitedFor = no.Why;
        run.WaitingSince = DateTimeOffset.Now;
    }

    async Task AdvanceNewChatAsync(PendingRun run, ScheduledTask task, SessionRecord record)
    {
        if (HandoffOf(run) is { Next: not ChildHandoff.Step.Go } early)
        {
            NotStarted(run, early);
            return;
        }
        var window = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, record.Id)) ?? State.Windows.FirstOrDefault();
        if (window is null)
        {
            Finish(run, false, "no window to open the new thread in");
            return;
        }
        var defaults = NewSession.DefaultsFor(State.Preferences, record.Launch.Provider ?? "chatgpt");
        // The task's thread's own choices; what it has from the defaults (or not at all) is the defaults' now, and follows them.
        var follows = NewSession.FollowFields.Where(f => record.Launch.FollowsDefaults?.Contains(f) == true || f switch
        {
            "model" => record.Launch.Model is null,
            "effort" => record.Launch.Effort is null,
            _ => record.Launch.PermissionMode is null,
        }).ToList();
        // The task's own model and effort (a cheaper run) take the place of the thread's, and do not follow the defaults.
        if (task.Model is not null) follows.Remove("model");
        if (task.Effort is not null) follows.Remove("effort");
        var parent = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
        var text = ScheduledTasks.ChildRunHeader(task.Name, parent) + "\n" + run.Text;
        // A prompt longer than a new thread takes goes through a file, as a long message typed in does.
        var newName = ScheduledTasks.RunThreadName(task, run.Since);
        string? file = null;
        if (text.Length > NewSession.MaxPrompt) text = ThroughFile(record, text, out file, newName);
        var request = new NewSessionRequest(record.Cwd, record.Launch.Provider ?? "chatgpt", newName,
            Model: task.Model ?? (follows.Contains("model") ? defaults.Model : record.Launch.Model),
            Effort: task.Effort ?? (follows.Contains("effort") ? defaults.Effort : record.Launch.Effort),
            PermissionMode: follows.Contains("permissionMode") ? defaults.PermissionMode : record.Launch.PermissionMode,
            InitialPrompt: text, Follows: follows, OpenedBy: record.Id, RunOf: task.Id);
        var made = Guid.NewGuid().ToString();
        // Until its start is sent (its spawn plan and its files come first) a stop keeps the run for the next start; from then on it is given
        // (PendingRun.AtStop, #1013).
        run.Typing = true;
        var asked = default(ChildHandoff);
        TaskCompletionSource<bool>? wait = null;
        string? error;
        try
        {
            (error, _) = await CreateSessionAsync(window.Id, request, _ => false, quiet: true, commit: () =>
            {
                asked = HandoffOf(run);
                if (asked.Next != ChildHandoff.Step.Go) return false;
                run.Committed = true;
                wait = AwaitSpawn(made);
                // A quit waits a little for it.
                writesBeforeEnter++;
                return true;
            }, sessionId: made);
        }
        finally
        {
            run.Typing = false;
            if (run.Committed) WriteEntered();
            else
            {
                run.WaitsAgain();
                DiscardUnsent([file]);
            }
        }
        if (asked.Next != ChildHandoff.Step.Go)
        {
            NotStarted(run, asked);
            return;
        }
        // Not made, and kept for the next start.
        if (Quitting && !run.Committed) return;
        if (wait is null || error is not (null or NotStartedError))
        {
            Finish(run, false, $"the new thread did not start: {error}");
            return;
        }
        // The new thread's run (its clock pulses until it is done).
        if (error is null && State.Sessions.ContainsKey(made)) taskActive[made] = new TaskActivity(DateTimeOffset.Now);
        var (given, _, result) = ChildHandoff.Started(error is null, error is null ? await ProcessRunsAsync(made, wait) : false, Connection is { IsOpen: true });
        if (!given) EndTaskActivity(made);
        // Accounted by a stop of Reframe, or dropped with its task, meanwhile.
        if (pendingRuns.GetValueOrDefault(task.Id) == run) Finish(run, given, result);
    }
}
