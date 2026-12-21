using System.Diagnostics;
using System.Text.Json.Nodes;
using System.Windows;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The threads' <c>rename_thread</c> tool: a thread renames another, as the list's Rename does (a running Claude
/// Code is told with /rename once it is idle). A thread the asker did not open is renamed after the user agrees in
/// Reframe's window, unless the asker is the manager thread.</summary>
sealed partial class ShellController
{
    async Task RenameThreadAsync(JsonObject hook)
    {
        var askerId = (string?)hook["sessionId"];
        string? Text(string key) => hook["payload"] is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) && s.Trim() is { Length: > 0 } t ? t : null;
        if (askerId is null || !State.Sessions.ContainsKey(askerId) || Text("rename") is not { } name) return;
        var outcome = Rename(askerId, name, Text("to"));
        TaskLog($"rename: {askerId}: \"{name}\" to \"{Text("to")}\": {outcome}");
        if (Runs(askerId)) await TypeIntoAsync(askerId, $"[Reframe: rename_thread \"{name}\": {outcome}]");
    }

    string Rename(string askerId, string name, string? to)
    {
        if (!Writable) return "not renamed: Reframe is watching read-only";
        if (to is null) return "not renamed: give the new name";
        if (to.Length > 100) to = to[..100].TrimEnd();
        var matches = ThreadsNamed(askerId, name);
        if (matches.Count == 0) return "not renamed: no thread has that name";
        if (matches.Count > 1) return "not renamed: more than one thread has that name; name the one you mean with its id in brackets: " + string.Join(", ", matches.Select(r => $"[{r.Id[..6]}] ({r.Lifecycle})"));
        var target = matches[0];
        var label = StateValues.SessionLabel(target.Name, target.ClaudeName, target.Cwd);
        if (string.Equals(label, to, StringComparison.Ordinal)) return $"it is already named \"{to}\"";
        // Names reach threads (message_thread, close_thread): another running thread of that name would make them ambiguous.
        if (ThreadsNamed(target.Id, to).Any(r => Runs(r.Id))) return $"not renamed: a running thread is already named \"{to}\"";
        if (SidebarDrop.ShownParent(target, State.Sessions) != askerId && State.Preferences.ManagerThread != askerId)
        {
            var window = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, target.Id)) ?? State.Windows.FirstOrDefault();
            var shownIn = windows.GetValueOrDefault(window?.Id ?? "");
            var asker = State.Sessions[askerId];
            var text = $"The thread \"{StateValues.SessionLabel(asker.Name, asker.ClaudeName, asker.Cwd)}\" asks to rename \"{label}\" to \"{to}\".";
            if (shownIn is null || MessageBox.Show(shownIn, text, "Reframe", MessageBoxButton.OKCancel, MessageBoxImage.Question) != MessageBoxResult.OK)
                return "not renamed: the user did not agree";
        }
        if (!ShellActions.Rename(State, target.Id, to)) return "not renamed: the thread is gone";
        Save();
        NameChanged(target.Id);
        SyncNames();
        Trace.WriteLine($"rename: {target.Id} renamed to \"{to}\"");
        return $"renamed from \"{label}\" to \"{to}\"";
    }
}
