using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    async Task AdvanceNewChatAsync(PendingRun run, ScheduledTask task, SessionRecord record)
    {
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
        if (text.Length > NewSession.MaxPrompt) text = ThroughFile(record, text, out _, newName);
        var request = new NewSessionRequest(record.Cwd, record.Launch.Provider ?? "chatgpt", newName,
            Model: task.Model ?? (follows.Contains("model") ? defaults.Model : record.Launch.Model),
            Effort: task.Effort ?? (follows.Contains("effort") ? defaults.Effort : record.Launch.Effort),
            PermissionMode: follows.Contains("permissionMode") ? defaults.PermissionMode : record.Launch.PermissionMode,
            InitialPrompt: text, Follows: follows, OpenedBy: record.Id, RunOf: task.Id);
        var made = Guid.NewGuid().ToString();
        // Until the new thread is made (its spawn plan comes first), a quit keeps the run for the next start; once
        // it is, the run is given.
        run.Typing = true;
        var (error, _) = await CreateSessionAsync(window.Id, request, _ => false, quiet: true, commit: () =>
        {
            // Its task can be deleted or moved while the thread is prepared.
            if (Quitting || run.Superseded) return false;
            run.Writing = true;
            return true;
        }, sessionId: made);
        // The shell stops and the thread was not made: the run stays as it is (Typing) for KeepPendingMessages,
        // or was kept already; it is not accounted here.
        if (Quitting && !run.Writing) return;
        run.Typing = false;
        if (error == "quitting") return;
        Finish(run, error is null, error is null ? "started a new thread" : $"the new thread did not start: {error}");
        // The new thread's run (its clock pulses until it is done).
        if (error is null && State.Sessions.ContainsKey(made)) taskActive[made] = new TaskActivity(DateTimeOffset.Now);
    }
}
