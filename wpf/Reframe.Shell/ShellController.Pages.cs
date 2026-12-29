using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Sales pages the clients of threads wanted to open in the browser (the host's page gate did not): each page of a thread is
/// told once, with a toast and in the top bar's warnings, and a click opens it. It can still be opened from the earlier ones there.</summary>
sealed partial class ShellController
{
    void SalesPageAsked(JsonObject asked)
    {
        if ((string?)asked["sessionId"] is not { Length: > 0 } id) return;
        var label = State.Sessions.TryGetValue(id, out var record) ? StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd) : "A thread";
        if (MonitorWarning.OfPage(id, label, asked["payload"], DateTimeOffset.Now.ToUnixTimeMilliseconds()) is not { } warning) return;
        Log($"sales page not opened: {warning.Id}");
        if (PageWarning(warning.Id) is not null) return;
        // Told before, and forgotten since with the earlier warnings.
        dismissedWarnings.Remove(warning.Id);
        AddWarning(warning);
        toasts?.Show(warning.Id, $"Page not opened: {label}", $"{warning.CommandLine}\nClick to open it.");
    }

    MonitorWarning? PageWarning(string id) =>
        warnings.Concat(resolvedWarnings.Select(r => r.Warning)).FirstOrDefault(w => w.Kind == MonitorWarning.SalesPage && w.Id == id);

    /// <summary>The user wants the page after all.</summary>
    public void OpenPage(MonitorWarning warning)
    {
        if (warning.Page is not { } page) return;
        ChatView.Browse(page);
        if (warnings.Remove(warning)) Resolve(warning, "opened");
    }

    /// <summary>A click on the toast of a page; false when it is about something else.</summary>
    bool OpenPageFromToast(string id)
    {
        if (PageWarning(id) is not { } warning) return false;
        OpenPage(warning);
        return true;
    }
}
