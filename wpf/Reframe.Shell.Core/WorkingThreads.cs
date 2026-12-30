namespace Reframe.Shell.Core;

/// <summary>One descendant thread currently at work, as shown above the chat view's message box.</summary>
public sealed record WorkingThread(
    string Id,
    string Name,
    string? ParentName,
    string Status,
    string? Provider,
    double LastActiveAt,
    string ConversationId,
    string? BackgroundLabel = null,
    DateTime? BackgroundSince = null);

/// <summary>Which descendant threads are at work, in what order, and how their lines and current action are worded.
/// Shared by the chat view's own "Working" line and its threads-at-work strip.</summary>
public static class WorkingThreads
{
    public const int MaxVisible = 4;

    /// <summary>At work: starting, working, needs you, or background work running. Ready, ended and error are not. A thread that waits for work that
    /// lets it go on by itself is listed with them too, whatever its sign: the shell tells that (<see cref="Select"/>'s atWork).</summary>
    public static bool IsAtWork(string status) => status is "starting" or "busy" or "waiting" or "background";

    public static string StatusWord(string status) => status switch
    {
        "waiting" => "Needs you",
        "busy" => "Working",
        "starting" => "Starting",
        "background" => "Background",
        "scheduled" => "Waiting",
        _ => SidebarView.StatusLabels.GetValueOrDefault(status, status),
    };

    public static string DisplayName(WorkingThread thread) =>
        string.IsNullOrEmpty(thread.ParentName) ? thread.Name : $"{thread.ParentName} \u203A {thread.Name}";

    public static string ProviderWord(string? provider) => provider switch
    {
        "chatgpt" => "ChatGPT",
        "anthropic" => "Claude",
        "gemini" => "Gemini",
        _ => "Unknown provider",
    };

    /// <summary>Finds all threads listed under <paramref name="rootId"/> in the sidebar's tree (at any depth) that are at work.
    /// Uses <see cref="SessionRecord.SidebarParent"/> when set (empty string means top-level), else <see cref="SessionRecord.OpenedBy"/>,
    /// with the same cycle guard as <see cref="SidebarChats.Build"/>. Needs-you comes first, then sidebar order (newest first). Paused ones are left out.</summary>
    /// <param name="statusOf">The status shown, as the thread's row and tile show it.</param>
    /// <param name="atWork">Whether the thread is among them; by its status without it.</param>
    public static List<WorkingThread> Select(
        string rootId,
        IReadOnlyDictionary<string, SessionRecord> sessions,
        Func<string, string> statusOf,
        Func<string, (string Label, DateTime Since)?>? backgroundOf = null,
        Func<string, bool>? atWork = null)
    {
        var result = new List<WorkingThread>();
        foreach (var (id, parentName) in Below(rootId, sessions))
        {
            var record = sessions[id];
            var status = statusOf(id);
            if (record.PausedAt is not null || !(atWork?.Invoke(id) ?? IsAtWork(status))) continue;
            var bg = status is "background" or "scheduled" or "ended" ? backgroundOf?.Invoke(id) : null;
            result.Add(new WorkingThread(
                id,
                StateValues.SessionLabel(record.Name, record.ClaudeName, record.Cwd),
                parentName,
                status,
                record.Launch.Provider,
                record.LastActiveAt,
                record.ClaudeSessionId,
                bg?.Label,
                bg?.Since));
        }
        return result
            .OrderBy(t => t.Status == "waiting" ? 0 : 1)
            .ToList();
    }

    /// <summary>How many of the threads below <paramref name="rootId"/> are paused: those <see cref="Select"/> leaves out for it.</summary>
    public static int PausedBelow(string rootId, IReadOnlyDictionary<string, SessionRecord> sessions) =>
        sessions.Values.Any(s => s.PausedAt is not null) ? Below(rootId, sessions).Count(t => sessions[t.Id].PausedAt is not null) : 0;

    /// <summary>The threads below <paramref name="rootId"/> in the order shown, each with the name of the one it is under when that is not the root.</summary>
    static List<(string Id, string? ParentName)> Below(string rootId, IReadOnlyDictionary<string, SessionRecord> sessions)
    {
        if (!sessions.ContainsKey(rootId)) return [];
        var parents = new Dictionary<string, string>(StringComparer.Ordinal);
        foreach (var (id, record) in sessions)
        {
            if ((record.SidebarParent ?? record.OpenedBy) is not { Length: > 0 } parent || !sessions.ContainsKey(parent)) continue;
            var up = parent;
            while (up != id && parents.TryGetValue(up, out var next)) up = next;
            if (up != id) parents[id] = parent;
        }
        var children = new Dictionary<string, List<string>>(StringComparer.Ordinal);
        foreach (var (id, parent) in parents)
        {
            if (!children.TryGetValue(parent, out var list)) children[parent] = list = [];
            list.Add(id);
        }
        foreach (var list in children.Values)
            list.Sort((a, b) =>
            {
                var cmp = sessions[b].LastActiveAt.CompareTo(sessions[a].LastActiveAt);
                return cmp != 0 ? cmp : string.CompareOrdinal(a, b);
            });
        var result = new List<(string, string?)>();
        var visited = new HashSet<string>(StringComparer.Ordinal) { rootId };
        void Visit(string id, string? parentName)
        {
            result.Add((id, parentName));
            var label = StateValues.SessionLabel(sessions[id].Name, sessions[id].ClaudeName, sessions[id].Cwd);
            if (children.TryGetValue(id, out var kids))
                foreach (var childId in kids)
                    if (visited.Add(childId)) Visit(childId, label);
        }
        if (children.TryGetValue(rootId, out var direct))
            foreach (var childId in direct)
                if (visited.Add(childId)) Visit(childId, null);
        return result;
    }

    public static (IReadOnlyList<WorkingThread> Shown, int Hidden) Visible(IReadOnlyList<WorkingThread> threads, bool showAll)
    {
        if (showAll || threads.Count <= MaxVisible) return (threads, 0);
        return (threads.Take(MaxVisible).ToList(), threads.Count - MaxVisible);
    }

    /// <summary>Combined limit of four lines for threads and the thread's own running work together; questions come first,
    /// then own running work, then other threads.</summary>
    public static (IReadOnlyList<WorkingThread> Threads, IReadOnlyList<RunningWork> Running, int Hidden) VisibleCombined(
        IReadOnlyList<WorkingThread> threads, IReadOnlyList<RunningWork> running, bool showAll)
    {
        var total = threads.Count + running.Count;
        if (showAll || total <= MaxVisible) return (threads, running, 0);
        var waiting = threads.Count(t => t.Status == "waiting");
        var shownWaiting = Math.Min(waiting, MaxVisible);
        var rem = MaxVisible - shownWaiting;
        var shownRunningCount = Math.Min(running.Count, rem);
        rem -= shownRunningCount;
        var shownOther = Math.Min(threads.Count - waiting, rem);
        var shownThreads = threads.Take(shownWaiting + shownOther).ToList();
        var shownRunning = running.Take(shownRunningCount).ToList();
        return (shownThreads, shownRunning, total - (shownThreads.Count + shownRunning.Count));
    }

    public static string HiddenSummary(IReadOnlyList<WorkingThread> hiddenThreads, IReadOnlyList<RunningWork> hiddenRunning)
    {
        var parts = new List<string>();
        if (hiddenThreads.Count > 0)
            parts.Add(hiddenThreads.Count == 1 ? "1 thread" : $"{hiddenThreads.Count} threads");
        if (hiddenRunning.Count > 0)
        {
            var shells = hiddenRunning.Count(r => r.Kind == RunningKind.Shell);
            var monitors = hiddenRunning.Count(r => r.Kind == RunningKind.Monitor);
            var agents = hiddenRunning.Count(r => r.Kind == RunningKind.Agent);
            var other = hiddenRunning.Count - shells - monitors - agents;
            if (shells > 0) parts.Add(shells == 1 ? "1 shell" : $"{shells} shells");
            if (monitors > 0) parts.Add(monitors == 1 ? "1 monitor" : $"{monitors} monitors");
            if (agents > 0) parts.Add(agents == 1 ? "1 agent" : $"{agents} agents");
            if (other > 0) parts.Add(other == 1 ? "1 task" : $"{other} tasks");
        }
        return parts.Count > 0 ? string.Join(", ", parts) + " more" : "";
    }

    public static string KindWord(RunningKind kind) => kind switch
    {
        RunningKind.Shell => "Shell",
        RunningKind.Monitor => "Monitor",
        RunningKind.Agent => "Agent",
        _ => "Running",
    };

    /// <param name="paused">How many threads below it are paused, and so not among <paramref name="threads"/>.</param>
    public static string Summary(IReadOnlyList<WorkingThread> threads, IReadOnlyList<RunningWork>? running = null, int paused = 0)
    {
        var parts = new List<string>();
        if (threads.Count > 0)
        {
            var waiting = threads.Count(t => t.Status == "waiting");
            var head = threads.Count == 1 ? "1 thread at work" : $"{threads.Count} threads at work";
            parts.Add(waiting > 0 ? $"{head}, {waiting} needs you" : head);
        }
        if (running is { Count: > 0 })
        {
            var shells = running.Count(r => r.Kind == RunningKind.Shell);
            var monitors = running.Count(r => r.Kind == RunningKind.Monitor);
            var agents = running.Count(r => r.Kind == RunningKind.Agent);
            var other = running.Count - shells - monitors - agents;
            if (shells > 0) parts.Add(shells == 1 ? "1 shell" : $"{shells} shells");
            if (monitors > 0) parts.Add(monitors == 1 ? "1 monitor" : $"{monitors} monitors");
            if (agents > 0) parts.Add(agents == 1 ? "1 agent" : $"{agents} agents");
            if (other > 0) parts.Add(other == 1 ? "1 task" : $"{other} tasks");
        }
        var atWork = string.Join(", ", parts);
        return paused == 0 ? atWork : atWork.Length == 0 ? $"{paused} paused" : $"{atWork} · {paused} paused";
    }

    public static string AccessibleName(RunningWork work, string? duration, string? until)
    {
        var parts = new List<string> { KindWord(work.Kind), work.Name };
        if (!string.IsNullOrEmpty(duration)) parts.Add(duration);
        if (!string.IsNullOrEmpty(until)) parts.Add(until);
        return string.Join(", ", parts);
    }

    public static string Verb(ToolCallItem call) => (call.Name switch
    {
        "Bash" => call.IsPending ? "Running" : "Ran",
        "Edit" or "MultiEdit" or "NotebookEdit" => call.IsPending ? "Editing" : "Edited",
        "Write" => call.IsPending ? "Writing" : "Wrote",
        "Read" => call.IsPending ? "Reading" : "Read",
        "Grep" or "Glob" => call.IsPending ? "Searching" : "Searched",
        "Task" or "Agent" => "Agent:",
        _ => call.Name,
    } + " " + call.Summary).TrimEnd();

    /// <summary>The pending step ("Running npm test"), "Thinking", or null when nothing is known.
    /// Shared by the chat view's "Working" line and each row of the threads-at-work strip.</summary>
    public static string? CurrentAction(ChatTurn? turn) => turn is null ? null
        : turn.Calls.LastOrDefault(c => c.IsPending) is { } call ? Verb(call)
        : turn.Steps.LastOrDefault() is ThinkingItem && turn.Answer.Count == 0 ? "Thinking"
        : null;

    public static string AccessibleName(WorkingThread thread, string? action, string? duration)
    {
        var parts = new List<string> { DisplayName(thread), StatusWord(thread.Status), ProviderWord(thread.Provider) };
        if (!string.IsNullOrEmpty(action)) parts.Add(action);
        if (!string.IsNullOrEmpty(duration)) parts.Add(duration);
        return string.Join(", ", parts);
    }
}
