using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

// The C# model of reframe's state.json, a port of src/shared/state.ts (the zod schema) for the WPF shell. Parsing
// (StateParser) accepts and rejects exactly what the TS parser does (src/main/state/store.ts `parse`), and fills in
// the same defaults for older files; test/state-fixtures holds the TS parser's results that the shell's tests check
// this port against. Unlike zod, which strips keys it does not know, every object keeps them in `Extra`, so a file
// written by a newer Electron build round-trips through the shell (StateJson.Write) without losing them.
// Enum values stay strings (checked against the allowed sets in StateValues), so they round-trip unchanged too.

/// <summary>Keys an object had that the schema does not know, in file order, kept for round-tripping.</summary>
public abstract class StateObject
{
    public Dictionary<string, JsonNode?> Extra { get; } = [];
}

/// <summary>The allowed values of the schema's enums (src/shared/state.ts, launch.ts, providers.ts).</summary>
public static class StateValues
{
    public const int StateVersion = 1;
    public static readonly IReadOnlyList<string> Providers = ["chatgpt", "anthropic", "gemini"];
    /// <summary>The Claude Code install whose sessions a provider's threads take over (Gemini's run agy, not Claude Code:
    /// a Claude Code session with a Gemini model is the ChatGPT install's).</summary>
    public static string ClientOf(string? provider) => provider == "anthropic" ? "anthropic" : "chatgpt";
    public static string ProviderLabel(string? provider) => provider switch
    {
        "chatgpt" => "ChatGPT", "anthropic" => "Anthropic", "gemini" => "Gemini", _ => "Provider not selected",
    };
    /// <summary>Who makes a provider's models, as messages between threads name it.</summary>
    public static string FamilyOf(string? provider) => provider switch
    {
        "anthropic" => "Claude (Anthropic)", "gemini" => "Gemini (Google)", _ => "OpenAI",
    };
    public static readonly IReadOnlyList<string> EffortLevels = ["low", "medium", "high", "xhigh", "max"];
    public static readonly IReadOnlyList<string> ThreadRoles = ["worker", "service", "reviewer"];
    /// <summary>What a permission mode is called where it is shown (the stored values are Claude Code's own words).</summary>
    public static string PermissionLabel(string? mode) => mode switch
    {
        null or "" or "Default" => "Default permissions",
        "acceptEdits" => "Accept edits",
        "auto" => "Auto",
        "bypassPermissions" => "Full access",
        "manual" => "Ask for everything",
        "dontAsk" => "Don't ask",
        "plan" => "Plan mode",
        _ => mode,
    };

    public static readonly IReadOnlyList<string> PermissionModes = ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];
    public static readonly IReadOnlyList<string> Sides = ["left", "right", "top", "bottom"];
    public static readonly IReadOnlyList<string> SplitDirections = ["row", "col"];
    public static readonly IReadOnlyList<string> ViewModes = ["single", "tiled"];
    public static readonly IReadOnlyList<string> Lifecycles = ["open", "ended"];
    public static readonly IReadOnlyList<string> Languages = ["system", "en", "de"];
    public static readonly IReadOnlyList<string> CloseWindow = ["ask", "end", "keep"];
    public const int FontSizeNormal = 13, FontSizeMin = 8, FontSizeMax = 32;
    public const int SidebarWidthNormal = 270, SidebarWidthMin = 200, SidebarWidthMax = 640;

    /// <summary>clampSidebarWidth: the stored width is clamped when used, never rejected.</summary>
    public static int ClampSidebarWidth(double? width) =>
        width is { } w && double.IsFinite(w)
            ? (int)Math.Round(Math.Min(SidebarWidthMax, Math.Max(SidebarWidthMin, w)), MidpointRounding.AwayFromZero)
            : SidebarWidthNormal;

    /// <summary>sessionLabel (src/shared/labels.ts): the user's name, else Claude Code's title, else the folder's name.</summary>
    public static string SessionLabel(string? name, string? title, string cwd)
    {
        if (!string.IsNullOrWhiteSpace(name)) return name.Trim();
        if (!string.IsNullOrWhiteSpace(title)) return title.Trim();
        return cwd.Split('\\', '/').LastOrDefault(p => p.Length > 0) ?? cwd;
    }
}

public sealed class AppState : StateObject
{
    public int Version { get; set; } = StateValues.StateVersion;
    /// <summary>By reframe session id, in file order.</summary>
    public Dictionary<string, SessionRecord> Sessions { get; set; } = [];
    public List<WindowState> Windows { get; set; } = [];
    public List<string> RecentFolders { get; set; } = [];
    /// <summary>Defaulted for files from before preferences existed.</summary>
    public Preferences Preferences { get; set; } = new();
    /// <summary>Pinned chats, by Claude session id.</summary>
    public List<string>? PinnedChats { get; set; }
    public List<string>? ExpandedProjects { get; set; }
    /// <summary>Read and dropped by reframe (0.10.0-claudegpt.4 stored the derived project groups).</summary>
    public List<FolderWorkspace>? FolderWorkspaces { get; set; }
    public List<ArchiveEntry>? Archives { get; set; }
    public List<string>? WslDistros { get; set; }
    /// <summary>Threads hidden from reframe (none for files from before 0.10.1-claudegpt.27).</summary>
    public List<HiddenThread> HiddenThreads { get; set; } = [];
    /// <summary>Sessions a terminal window dropped on reframe is no longer offered for (null: none yet). They can still
    /// be taken over from their list entry's menu.</summary>
    public List<TakeoverExclusion>? TakeoverExclusions { get; set; }

    /// <summary>defaultState(): one empty window, default preferences.</summary>
    public static AppState CreateDefault() => new() { Windows = [WindowState.Empty(Guid.NewGuid().ToString())] };
}

public sealed class SessionRecord : StateObject
{
    public string Id { get; set; } = "";
    /// <summary>Changes on /clear.</summary>
    public string ClaudeSessionId { get; set; } = "";
    public string Cwd { get; set; } = "";
    /// <summary>The name reframe shows; without one, Claude Code's name for the session.</summary>
    public string? Name { get; set; }
    /// <summary>The --name Claude Code gets: absent (<see cref="HasClaudeName"/> false), null for none, or a name.</summary>
    public string? ClaudeName { get; set; }
    public bool HasClaudeName { get; set; }
    public LaunchOptions Launch { get; set; } = new();
    /// <summary>"open" or "ended".</summary>
    public string Lifecycle { get; set; } = "open";
    public double CreatedAt { get; set; }
    /// <summary>When it was last used (a prompt, or Claude done or asking), in ms since the epoch.</summary>
    public double LastActiveAt { get; set; }
    public double? Pid { get; set; }
    public double? LinuxPid { get; set; }
    public bool? Used { get; set; }
    /// <summary>The id of the thread that opened this one (its open_thread tool), or null; that thread owns it (it may delete it).</summary>
    public string? OpenedBy { get; set; }
    /// <summary>The new_chat task that started it for one run: it is deleted after that run (<see cref="ScheduledTasks.IsRunThread"/>).
    /// Null for any other thread, and from when the user writes in it or it is renamed: it is theirs then, and stays.</summary>
    public string? RunOf { get; set; }
    /// <summary>When it was made for that run (ms since the epoch): its name does not tell then whether it is a run's. Null in a
    /// record from before this was kept.</summary>
    public double? RunAt { get; set; }
    /// <summary>When "End idle threads after" ended it (ms since the epoch), until it starts again: a start of Reframe
    /// does not resume it.</summary>
    public double? IdleEndedAt { get; set; }
    /// <summary>Where the sidebar lists it, set by dragging its row: null under <see cref="OpenedBy"/>, "" at the top level,
    /// or a thread's id. Display only: who owns it stays <see cref="OpenedBy"/>.</summary>
    public string? SidebarParent { get; set; }
    /// <summary>True while its opener awaits its report (<see cref="SubthreadReports"/>): kept here so a reload or an
    /// update restart while it works does not lose the wait.</summary>
    public bool? AwaitsReport { get; set; }
    /// <summary>The threads awaiting its report (<see cref="SubthreadReports"/>): its working parent by default, a peer
    /// with message_thread's expect_report. Null when none; <see cref="AwaitsReport"/> is written beside it for older
    /// versions.</summary>
    public List<ReportWait>? ReportWaits { get; set; }
    /// <summary>Its goal (<see cref="ThreadGoals"/>): the condition that must hold before it may stop, or null.</summary>
    public string? Goal { get; set; }
    /// <summary>The goal its Claude Code was last given with /goal (null: none, or cleared).</summary>
    public string? GoalSent { get; set; }
    /// <summary>Its notifications: true on, false muted, null its default (<see cref="Notifications.Muted"/>).</summary>
    public bool? Notify { get; set; }
    /// <summary>When the top bar's Pause paused it (ms since the epoch), until Continue or the user's own prompt: the
    /// messages and task runs for it wait meanwhile. Kept here so a restart keeps the pause.</summary>
    public double? PausedAt { get; set; }
    /// <summary>The thread's role when opened by another thread ("worker", "service", "reviewer"), or null.</summary>
    public string? Role { get; set; }
    /// <summary>Why this thread's provider was chosen (e.g. "Gemini: 95% left, resets in 19 h"), or null.</summary>
    public string? Why { get; set; }
    /// <summary>The delivery its work is part of (e.g. "owner/repo#12"), as its opener named it (<see cref="Deliveries"/>), or null.</summary>
    public string? Delivers { get; set; }
}

public sealed class LaunchOptions : StateObject
{
    public string? Provider { get; set; }
    public string? Model { get; set; }
    public string? Effort { get; set; }
    public string? PermissionMode { get; set; }
    public bool? Worktree { get; set; }
    public string? WorktreeName { get; set; }
    public List<string>? AddDirs { get; set; }
    public string? InitialPrompt { get; set; }
    public bool? WorktreeCreated { get; set; }
    /// <summary>The choices ("model", "effort", "permissionMode") the thread took from its provider's defaults: they follow
    /// a change of those defaults until changed for this thread. Null: none (all its own).</summary>
    public List<string>? FollowsDefaults { get; set; }
}

public sealed class Bounds : StateObject
{
    public double X { get; set; }
    public double Y { get; set; }
    public double Width { get; set; }
    public double Height { get; set; }
}

public sealed class WindowState : StateObject
{
    public string Id { get; set; } = "";
    public Bounds? Bounds { get; set; }
    public bool Maximized { get; set; }
    public bool? Fullscreen { get; set; }
    public bool Hidden { get; set; }
    public LayoutNode? Layout { get; set; }
    public List<DockEntry> Dock { get; set; } = [];
    public bool? SidebarOpen { get; set; }
    public string? ActiveProject { get; set; }
    /// <summary>"single" or "tiled"; absent (older files) means tiled.</summary>
    public string? ViewMode { get; set; }
    /// <summary>The thread a single window shows (kept so a restart shows it again).</summary>
    public string? Selected { get; set; }

    public static WindowState Empty(string id) => new() { Id = id };
}

public abstract class LayoutNode : StateObject;

public sealed class TileNode : LayoutNode
{
    public string SessionId { get; set; } = "";
}

public sealed class SplitNode : LayoutNode
{
    public string Id { get; set; } = "";
    /// <summary>"row" or "col".</summary>
    public string Dir { get; set; } = "row";
    /// <summary>At least two.</summary>
    public List<LayoutNode> Children { get; set; } = [];
    public List<double> Sizes { get; set; } = [];
}

public sealed class GroupNode : LayoutNode
{
    public string Id { get; set; } = "";
    public string Name { get; set; } = "";
    public string Color { get; set; } = "";
    public LayoutNode Child { get; set; } = null!;
}

public sealed class RestoreHint : StateObject
{
    public string Anchor { get; set; } = "";
    public string Side { get; set; } = "left";
    public double Ratio { get; set; }
    public double? Share { get; set; }
}

public abstract class DockEntry : StateObject
{
    public RestoreHint? Hint { get; set; }
}

public sealed class DockTile : DockEntry
{
    public string SessionId { get; set; } = "";
}

public sealed class DockGroup : DockEntry
{
    public GroupNode Node { get; set; } = null!;
}

public sealed class ProviderDefaults : StateObject
{
    public string? Model { get; set; }
    public string? Effort { get; set; }
    public string? PermissionMode { get; set; }
    public List<string>? AddDirs { get; set; }
}

/// <summary>A named launch preset of one provider's Claude (Settings › Profiles): what New session starts with when it is picked.</summary>
public sealed class LaunchProfile : StateObject
{
    public string Id { get; set; } = "";
    public string Name { get; set; } = "";
    public string Provider { get; set; } = "anthropic";
    public string? Model { get; set; }
    public string? Effort { get; set; }
    public string? PermissionMode { get; set; }
    public List<string>? AddDirs { get; set; }

    public LaunchProfile Clone()
    {
        var copy = new LaunchProfile { Id = Id, Name = Name, Provider = Provider, Model = Model, Effort = Effort, PermissionMode = PermissionMode, AddDirs = AddDirs?.ToList() };
        foreach (var (key, value) in Extra) copy.Extra[key] = value?.DeepClone();
        return copy;
    }
}

public sealed class ProviderDefaultsSet : StateObject
{
    public ProviderDefaults? Chatgpt { get; set; }
    public ProviderDefaults? Anthropic { get; set; }
    public ProviderDefaults? Gemini { get; set; }

    public ProviderDefaults? Of(string? provider) => provider switch { "anthropic" => Anthropic, "gemini" => Gemini, _ => Chatgpt };

    public void Put(string? provider, ProviderDefaults defaults)
    {
        if (provider == "anthropic") Anthropic = defaults;
        else if (provider == "gemini") Gemini = defaults;
        else Chatgpt = defaults;
    }
}

public readonly record struct TerminalSize(int Columns, int Rows)
{
    public static readonly TerminalSize Default = new(120, 32);
    /// <summary>One a thread can start at (not a tile squeezed to a sliver, nor a damaged value).</summary>
    public bool Usable => Columns is >= 40 and <= 1000 && Rows is >= 10 and <= 500;
}

public sealed class Preferences : StateObject
{
    public string? ArchiveRoot { get; set; }
    public string Language { get; set; } = "system";
    public int FontSize { get; set; } = StateValues.FontSizeNormal;
    /// <summary>As stored; use <see cref="StateValues.ClampSidebarWidth"/>.</summary>
    public double? SidebarWidth { get; set; }
    public bool SnapToGrid { get; set; } = true;
    public bool CheckForUpdates { get; set; } = true;
    public bool LookInWsl { get; set; }
    public string CloseWindow { get; set; } = "ask";
    public bool GpuAcceleration { get; set; }
    public string? ClaudeBin { get; set; }
    public string? DefaultModel { get; set; }
    public string? DefaultEffort { get; set; }
    public string? DefaultPermissionMode { get; set; }
    public ProviderDefaultsSet? ProviderDefaults { get; set; }
    /// <summary>The named launch profiles (Settings › Profiles), all providers; null when there are none.</summary>
    public List<LaunchProfile>? Profiles { get; set; }
    /// <summary>Quitting leaves a Task Scheduler task that starts reframe when the next scheduled task is due.</summary>
    public bool WakeForTasks { get; set; }
    /// <summary>Toasts and taskbar flashes for threads another thread opened (open_thread); off by default.</summary>
    public bool NotifySubthreads { get; set; }
    /// <summary>Once a week, the threads that made Temp folders untouched for a week are woken one at a time and asked to
    /// tidy them up (ShellController.Cleanup); on by default.</summary>
    public bool WeeklyCleanup { get; set; } = true;
    /// <summary>The folders added to the ledger's roots (<see cref="LedgerRoots"/>); null when there are none.</summary>
    public List<string>? LedgerFolders { get; set; }
    /// <summary>Threads show the Chat view instead of the terminal (the Chat / Terminal button sets it for all of them).</summary>
    public bool ChatView { get; set; }
    /// <summary>Whether the threads-at-work strip above the chat view's message box is folded to one line.</summary>
    public bool ChatThreadsFolded { get; set; }
    /// <summary>The chat view: long code lines wrap; how wide its column may get ("comfortable", "wide", "full").</summary>
    public bool WrapCode { get; set; } = true;
    public string ChatWidth { get; set; } = "comfortable";
    /// <summary>Claude Code keeps a checklist only when it is started with its tools for one.</summary>
    public bool TaskList { get; set; } = true;
    /// <summary>Claude in Chrome for Anthropic sessions: true starts them with --chrome, false with --no-chrome, null leaves it to the CLI's own setting.</summary>
    public bool? BrowserAnthropic { get; set; }
    /// <summary>The same for ChatGPT (ClaudeGPT) sessions.</summary>
    public bool? BrowserChatgpt { get; set; }
    /// <summary>The session id of the thread that manages the app (it maintains Reframe itself): it may delete any thread, not only
    /// those it opened. Archiving or deleting one it did not open still asks the user once per batch.</summary>
    public string? ManagerThread { get; set; }
    /// <summary>Hours after which a thread that ended is closed (its tile removed, the thread kept in the list); 0: never.</summary>
    public int CloseEndedAfterHours { get; set; }
    /// <summary>Minutes a thread stays running, idle, before it is ended (0: never); null follows the default,
    /// <see cref="EndAfterRunDefault"/>. Named after the scheduled runs it first covered (kept for the saved choice).</summary>
    public int? EndAfterRunMinutes { get; set; }
    public const int EndAfterRunDefault = 60;
    public int EndAfterRun => EndAfterRunMinutes ?? EndAfterRunDefault;
    /// <summary>The size of the terminal shown last: a session starts at it, so that one started out of view does not draw
    /// at another width than the tile it is shown in later.</summary>
    public TerminalSize Terminal { get; set; } = TerminalSize.Default;
}

/// <summary>A thread awaiting another's report: from when its message to it was typed in.</summary>
public sealed class ReportWait : StateObject
{
    /// <summary>The awaiting thread's id; null for the thread's working parent, whichever it is when the report is due
    /// (<see cref="SidebarDrop.ShownParent"/>).</summary>
    public string? To { get; set; }
    /// <summary>The thread has worked since the message went in (busy): its next stop decides.</summary>
    public bool? Started { get; set; }
    /// <summary>When it last messaged the awaiting thread meanwhile (unix ms): its report if close to its stop.</summary>
    public double? MessagedAt { get; set; }
    /// <summary>When it last stopped after working (unix ms), so a reload during the check judges that stop.</summary>
    public double? StoppedAt { get; set; }
    /// <summary>When its message was written into the thread (unix ms): a thread that worked on it while reframe was
    /// away shows it by a transcript written since.</summary>
    public double? ArmedAt { get; set; }
}

public sealed class HiddenThread : StateObject
{
    public string ClaudeSessionId { get; set; } = "";
    /// <summary>Its title when it was hidden.</summary>
    public string Label { get; set; } = "";
    public string Cwd { get; set; } = "";
    public string? Distro { get; set; }
    public double HiddenAt { get; set; }
}

/// <summary>A session the takeover popup leaves alone, with what Settings shows to remove the exclusion.</summary>
public sealed class TakeoverExclusion : StateObject
{
    public string ClaudeSessionId { get; set; } = "";
    public string Label { get; set; } = "";
    public string Cwd { get; set; } = "";
    public double ExcludedAt { get; set; }
}

public sealed class FolderLocation : StateObject
{
    public string Cwd { get; set; } = "";
    public string Provider { get; set; } = "";
    public List<string> SessionIds { get; set; } = [];
}

public sealed class FolderWorkspace : StateObject
{
    public string Id { get; set; } = "";
    public string Cwd { get; set; } = "";
    public string Name { get; set; } = "";
    public List<string> SessionIds { get; set; } = [];
    public string? Provider { get; set; }
    public List<FolderLocation>? Locations { get; set; }
}

public sealed class ArchiveEntry : StateObject
{
    public string Id { get; set; } = "";
    public string Label { get; set; } = "";
    public string Cwd { get; set; } = "";
    public string? Provider { get; set; }
    public string Archive { get; set; } = "";
    public string Sha256 { get; set; } = "";
    public string Operation { get; set; } = "";
    public bool? Partial { get; set; }
}
