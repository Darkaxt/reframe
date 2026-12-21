using System.Diagnostics;
using System.IO;
using System.Text.Json.Nodes;
using System.Windows;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The threads' <c>move_thread</c> tool: a thread opened in one folder (its opener's) goes on in the folder its
/// work belongs to. Its conversation's files move to that folder's Claude Code project, the thread's folder becomes that
/// one (its tasks, bound to the thread, follow), and a running thread resumes its own conversation there, as a client
/// move does: only once it is quiet. A thread the asker did not open moves after the user agrees in Reframe's window,
/// unless the asker is the manager thread. A moved thread is listed in its new project on its own, not under its opener.</summary>
sealed partial class ShellController
{
    async Task MoveThreadAsync(JsonObject hook)
    {
        var askerId = (string?)hook["sessionId"];
        string? Text(string key) => hook["payload"] is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) && s.Trim() is { Length: > 0 } t ? t : null;
        if (askerId is null || !State.Sessions.ContainsKey(askerId) || Text("move") is not { } name) return;
        var folder = Text("folder") is { } asked ? Path.TrimEndingDirectorySeparator(asked.Replace('/', '\\')) : null;
        var outcome = await MoveAsync(askerId, name, folder);
        TaskLog($"move: {askerId}: \"{name}\" to {folder}: {outcome}");
        if (Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: move_thread \"{name}\": {outcome}]");
    }

    async Task<string> MoveAsync(string askerId, string name, string? folder)
    {
        if (!Writable) return "not moved: Reframe is watching read-only";
        if (folder is null) return "not moved: give the folder to move it to";
        var matches = ThreadsNamed(askerId, name);
        if (matches.Count == 0) return "not moved: no thread has that name";
        if (matches.Count > 1) return "not moved: more than one thread has that name; name the one you mean with its id in brackets: " + string.Join(", ", matches.Select(r => $"[{r.Id[..6]}] ({r.Lifecycle})"));
        var target = matches[0];
        var id = target.Id;
        if (target.Launch.Provider == "gemini") return "not moved: a Gemini thread's conversation is not kept by folder; open a new thread there instead";
        if (ThreadFolders.SameFolder(target.Cwd, folder))
        {
            // Moved before moves listed a thread on its own: it still stood under its opener. Asking again sets that right.
            if (target.OpenedBy is not { Length: > 0 } || target.SidebarParent is not null) return $"it already works in {folder}";
            target.SidebarParent = "";
            Save();
            SessionChanged(id);
            return $"it already works in {folder}; it is now listed in that folder's project on its own, not under its opener";
        }
        var home = ClaudeRegistry.Home();
        string? claudeJson = null;
        try
        {
            claudeJson = File.ReadAllText(ThreadFolders.ClaudeJsonPath(home));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        if (!ThreadFolders.Trusted(target.Launch.Provider ?? "anthropic", folder, State.Sessions.Values, claudeJson))
            return $"not moved: {folder} is not a folder Claude Code trusts yet (no thread has worked there); the user opens a thread there once first";
        var window = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, id));
        if (SidebarDrop.ShownParent(target, State.Sessions) != askerId && State.Preferences.ManagerThread != askerId)
        {
            var shownIn = windows.GetValueOrDefault((window ?? State.Windows.FirstOrDefault())?.Id ?? "");
            var asker = State.Sessions[askerId];
            var label = StateValues.SessionLabel(target.Name, target.ClaudeName, target.Cwd);
            var text = $"The thread \"{StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd)}\" asks to move \"{label}\" from {target.Cwd} to {folder}. Its conversation goes on there.";
            if (shownIn is null || MessageBox.Show(shownIn, text, "Reframe", MessageBoxButton.OKCancel, MessageBoxImage.Question) != MessageBoxResult.OK)
                return "not moved: the user did not agree";
        }
        var running = Runs(id);
        if (running)
        {
            var busy = window is null ? "has no tile" : ClientMoveWaitsFor(id, target, DateTimeOffset.Now) is { } waits ? $"is not quiet ({waits})" : null;
            if (busy is not null) return $"not moved: it {busy}; ask again once it is idle";
        }
        var wake = WakeupOf(id);
        if (running) clientMoving.Add(id);
        try
        {
            if (running && HostSessions.TryGetValue(id, out var hosted))
            {
                HostSessions.Remove(id);
                EndInHost(id, hosted);
                HostStatus.Remove(id);
                HeaderChanged(id);
                if (!await ExitedAsync(hosted.Pid, TimeSpan.FromSeconds(15)))
                {
                    Trace.WriteLine($"move: {id}: its client (pid {hosted.Pid}) did not exit in 15 s; nothing moved");
                    if (!Quitting) await StartOrTakeOverAsync(id, "resume", window!.Id);
                    return "not moved: its client did not exit; it runs where it was";
                }
            }
            if (Quitting) return "not moved: Reframe is quitting";
            var claudeId = target.ClaudeSessionId;
            HistoryBusy.Add(claudeId);
            string? failure;
            try
            {
                failure = await System.Threading.Tasks.Task.Run(() => ThreadFolders.MoveConversation(home, claudeId, folder));
            }
            finally
            {
                HistoryBusy.Remove(claudeId);
            }
            var from = target.Cwd;
            if (failure is null)
            {
                target.Cwd = folder;
                // It now belongs to that folder's project: the sidebar lists it there on its own, not under its opener
                // (who keeps owning it, as dragging its row out does).
                if (target.OpenedBy is { Length: > 0 }) target.SidebarParent = "";
                Save();
                Trace.WriteLine($"move: {id} moved from {from} to {folder}");
            }
            if (running && window is not null)
            {
                target.Lifecycle = "open";
                await StartOrTakeOverAsync(id, "resume", window.Id);
                if (HostSessions.ContainsKey(id) && wake is not null) carriedWakeups[id] = wake;
            }
            SessionChanged(id);
            if (failure is not null) return $"not moved: {failure}; it {(running ? "runs" : "stays")} where it was";
            var transcript = ClaudeRegistry.TranscriptFile(home, claudeId);
            var state = !running ? "it stays ended until it is resumed" : HostSessions.ContainsKey(id) ? "it runs again there with its own conversation" : $"it did not start again ({startErrors.GetValueOrDefault(id) ?? "unknown"}); Resume starts it there";
            return $"moved from {from} to {folder}; {state}. Its transcript: {transcript}";
        }
        finally
        {
            clientMoving.Remove(id);
            SessionChanged(id);
        }
    }
}
