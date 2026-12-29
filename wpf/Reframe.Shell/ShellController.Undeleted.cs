using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Finished scheduled runs' threads that could not be deleted (<see cref="UndeletedRuns"/>): told once with a toast, and
/// in the top bar's warnings until they are gone.</summary>
sealed partial class ShellController
{
    UndeletedRuns? undeletedRuns;
    UndeletedRuns Undeleted => undeletedRuns ??= new(Path.Combine(App.ProfileDir, "undeleted-runs.json"));
    bool undeletedShown;

    /// <summary>At each sweep: those told of before Reframe's start are in the warnings again (no toast), and one that is gone, or
    /// was made the user's own, has none.</summary>
    void ShowUndeleted()
    {
        foreach (var id in Undeleted.Ids)
            if (!State.Sessions.TryGetValue(id, out var record) || !ScheduledTasks.IsRunThread(record, tasks)) NoLongerUndeleted(id);
        if (undeletedShown) return;
        undeletedShown = true;
        foreach (var run in Undeleted.Shown.ToList()) AddWarning(MonitorWarning.Of(run));
    }

    /// <summary>After a try: those deleted, and those that failed once more. One left alone on purpose counts as neither.</summary>
    void TellUndeleted(IReadOnlyList<string> tried, IReadOnlyList<ChatBatchEntry> results)
    {
        foreach (var id in tried)
        {
            if (!State.Sessions.TryGetValue(id, out var record))
            {
                NoLongerUndeleted(id);
                continue;
            }
            if (results.FirstOrDefault(r => r.Id == id || SidebarChats.ParseChatKey(r.Id)?.Id == record.ClaudeSessionId)?.Failure is not { } failure) continue;
            var name = StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd);
            var (run, tell) = Undeleted.Failed(id, name, failure, DateTimeOffset.Now.ToUnixTimeMilliseconds());
            TaskLog($"{id}: not deleted, {run.Failures} time(s) in a row: {failure.Text}");
            if (run.Told.Count == 0 || run.Dismissed) continue;
            var warning = MonitorWarning.Of(run);
            dismissedWarnings.Remove(warning.Id);
            warnings.RemoveAll(w => w.Id == warning.Id);
            AddWarning(warning);
            if (tell) toasts?.Show(id, $"Not deleted: {name}", failure.Text);
        }
    }

    void NoLongerUndeleted(string id)
    {
        if (Undeleted.Over(id)) RemoveWarning($"{MonitorWarning.Undeleted}:{id}", State.Sessions.ContainsKey(id) ? "kept" : "deleted");
    }
}
