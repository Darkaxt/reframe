using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Keeps archives, deletions and restores of Agent chats and state.json together (<see cref="AgentArchive"/>):
/// the record of each one stays until the state that shows it is on disk.</summary>
sealed partial class ShellController
{
    /// <summary>Set once state.json was read: a state that could not be read must not be written back.</summary>
    bool stateLoaded;

    /// <summary>Finishes what a crash or a failed save interrupted: at the start for every chat, before any window or
    /// session opens, and for one chat (whose HistoryBusy the caller holds) before its next change. The files are
    /// handled off the UI thread. Without a record nothing changes and nothing is saved.</summary>
    public async Task RecoverAgentHistoryAsync(string? only = null)
    {
        if (Fixture is not null || !Writable || !stateLoaded || Quitting) return;
        try
        {
            var busy = HistoryBusy.ToHashSet(StringComparer.OrdinalIgnoreCase);
            var recovery = await Task.Run(() => AgentArchive.Recover(App.ProfileDir,
                id => only is null ? !busy.Contains(id) : string.Equals(id, only, StringComparison.OrdinalIgnoreCase)));
            if (recovery.Remaining > 0) Log($"agent history: {recovery.Remaining} interrupted operation(s) cannot be finished yet (a file is in use, or an archive or record is missing or changed); their records stay");
            if (recovery.Outcomes.Count == 0) return;
            var changed = false;
            foreach (var outcome in recovery.Outcomes)
            {
                changed |= ChatHistory.Recovered(State, outcome, Now());
                Log($"agent history: {outcome.Chat.Id} recovered as {outcome.Kind}");
            }
            if (changed) foreach (var window in windows.Values) window.ListChanged();
            if (!await StateOnDiskAsync()) return;
            await Task.Run(() =>
            {
                foreach (var outcome in recovery.Outcomes) AgentArchive.Confirm(App.ProfileDir, outcome.Chat.Id);
            });
        }
        catch (Exception e)
        {
            // The records stay for the next try; the shell starts without it.
            Log($"agent history recovery failed: {e.GetType().Name}: {e.Message}");
        }
    }

    /// <summary>The state shows this chat's archive, deletion or restore: once it is on disk, its record goes.</summary>
    public async Task AgentHistorySavedAsync(string conversation)
    {
        if (!await StateOnDiskAsync()) Log($"agent history: the state with {conversation} is not on disk yet; its record stays");
        else if (!await Task.Run(() => AgentArchive.Confirm(App.ProfileDir, conversation))) Log($"agent history: the last change of {conversation} cannot be finished yet (a file is in use, or its archive or record is missing or changed); its record stays");
    }

    async Task<bool> StateOnDiskAsync()
    {
        Save();
        return Store is { } store && await store.SavedAsync(TimeSpan.FromSeconds(10));
    }
}
