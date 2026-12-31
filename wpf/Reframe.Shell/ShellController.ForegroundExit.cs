using Reframe.Shell.Core;
using WindowState = Reframe.Shell.Core.WindowState;

namespace Reframe.Shell;

sealed partial class ShellController
{
    const string InspectingExit = "Inspecting worktree before exit…";
    const string ApplyingExit = "Applying worktree exit decision…";
    readonly Dictionary<string, string> foregroundExitNotices = [];

    public string AgentPreviewWithExitNotice(string sessionId)
    {
        var preview = AgentPreview(sessionId);
        if (!foregroundExitNotices.TryGetValue(sessionId, out var notice)) return preview;
        return preview.Length == 0 ? notice : $"{notice}\n\n{preview}";
    }

    internal static string? ForegroundExitBlock(string status, string? error, bool sameWorktreeRevision)
    {
        if (status != "idle" || error is "A turn is already running" or "Session is busy")
            return "Worktree exit not started. Wait for the session to become idle, or interrupt the active turn, then retry Close.";
        if (!sameWorktreeRevision)
            return "Worktree state changed during exit. Retry Close to inspect it again.";
        return null;
    }

    WindowState? WindowForExit(string windowId) => State.Windows.FirstOrDefault(w => w.Id == windowId);

    public async Task EndGroupAsync(string windowId, IReadOnlyList<string> sessions)
    {
        if (Quitting || !Writable || !askingToClose.Add(windowId)) return;
        try
        {
            await EndForegroundBatchAsync(windowId, sessions);
            if (!Quitting) CloseIfEmpty(windowId);
        }
        finally
        {
            askingToClose.Remove(windowId);
        }
    }

    async Task EndForegroundBatchAsync(string windowId, IReadOnlyList<string> sessions)
    {
        foreach (var id in sessions)
        {
            if (Quitting || WindowForExit(windowId) is not { } current) return;
            if (LayoutActions.WindowHasSession(current, id))
                await RequestEndSessionAsync(windowId, id, closeIfEmpty: false);
        }
    }
}
