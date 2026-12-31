// Foreground worktree status, exit preview, history/handoff models, trusted IDE discovery and command routing (#402 T10/T11/T16-T19).
using System.IO;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

public sealed record AgentWorktreeRetained(string? Name, string? Path, string? Branch);

static class AgentWorktreeBranch
{
    public static string? Display(string? state, string? branch) => state switch
    {
        "detached" => "detached HEAD",
        "attached" when !string.IsNullOrWhiteSpace(branch) => branch,
        null when !string.IsNullOrWhiteSpace(branch) => branch, // older host or capture
        null => null,
        _ => "branch unknown",
    };
}

public sealed record AgentWorktreeStatus(
    string State,
    string? Name,
    string? Path,
    string? Branch,
    string? OriginalCwd,
    string? OriginalBranch,
    string? Cwd,
    string? Backend,
    string? Notice,
    string? ManualGit,
    bool CanRemove,
    string? Recovery,
    IReadOnlyList<AgentWorktreeRetained> Retained,
    string? BranchState = null)
{
    public bool IsActive => State == "active";
    public bool IsRecovery => State == "recovery";

    public string EffectiveCwd(string fallbackCwd) =>
        !string.IsNullOrWhiteSpace(Cwd) ? Cwd
        : !string.IsNullOrWhiteSpace(Path) ? Path
        : fallbackCwd;

    public string? FormatBadge()
    {
        if (IsRecovery) return "worktree: recovery";
        if (!IsActive) return null;
        var label = !string.IsNullOrWhiteSpace(Name) ? Name : System.IO.Path.GetFileName(Path ?? "");
        if (string.IsNullOrWhiteSpace(label)) label = "active";
        var head = AgentWorktreeBranch.Display(BranchState, Branch);
        return head is null ? $"worktree: {label}" : $"worktree: {label} ({head})";
    }

    public string FormatTooltip(string fallbackCwd)
    {
        var lines = new List<string>();
        if (IsRecovery)
        {
            lines.Add("Worktree recovery required");
            if (!string.IsNullOrWhiteSpace(Recovery)) lines.Add(Recovery);
        }
        else if (IsActive)
        {
            lines.Add($"Worktree: {Name ?? "(unnamed)"}");
            if (AgentWorktreeBranch.Display(BranchState, Branch) is { } head)
                lines.Add(BranchState is null ? $"Branch: {head}" : $"Current checkout: {head}");
            if (!string.IsNullOrWhiteSpace(Path)) lines.Add($"Checkout: {Path}");
            if (!string.IsNullOrWhiteSpace(OriginalCwd)) lines.Add($"Return path: {OriginalCwd}");
            if (!string.IsNullOrWhiteSpace(OriginalBranch)) lines.Add($"Original branch: {OriginalBranch}");
        }
        lines.Add($"Effective cwd: {EffectiveCwd(fallbackCwd)}");
        if (!string.IsNullOrWhiteSpace(Notice)) lines.Add(Notice);
        return string.Join("\n", lines);
    }

    public static AgentWorktreeStatus? FromJson(JsonNode? node)
    {
        if (node is not JsonObject o) return null;
        var state = (string?)o["state"] ?? "none";
        var retained = new List<AgentWorktreeRetained>();
        if (o["retained"] is JsonArray arr)
        {
            foreach (var item in arr.OfType<JsonObject>())
                retained.Add(new AgentWorktreeRetained((string?)item["name"], (string?)item["path"], (string?)item["branch"]));
        }
        return new AgentWorktreeStatus(
            state,
            (string?)o["name"],
            (string?)o["path"],
            (string?)o["branch"],
            (string?)o["originalCwd"],
            (string?)o["originalBranch"],
            (string?)o["cwd"],
            (string?)o["backend"],
            (string?)o["notice"],
            (string?)o["manualGit"],
            (bool?)o["canRemove"] == true,
            (string?)o["recovery"],
            retained,
            (string?)o["branchState"]);
    }
}

public enum AgentWorktreeExitChoice
{
    Cancel,
    Keep,
    Remove,
}

public sealed record AgentWorktreeExitPreview(
    bool Active,
    string State,
    bool CanRemove,
    bool DiscardRequired,
    string? Name,
    string? Path,
    string? Branch,
    string? Backend,
    string? ReturnTo,
    int? Files,
    int? Ignored,
    int? Commits,
    int BackgroundCommands,
    string? Reason,
    string? BranchState = null)
{
    public string RemoveCommand() => DiscardRequired ? "/worktree remove --discard" : "/worktree remove";

    public string FormatSummary()
    {
        var lines = new List<string>();
        var head = AgentWorktreeBranch.Display(BranchState, Branch);
        if (BranchState is not null && head is not null) lines.Add($"Current checkout: {head}");
        var commitLocation = BranchState is null ? $"on {head ?? "the worktree branch"}" : "in this checkout";
        if (State == "changed")
        {
            var files = Files ?? 0;
            var commits = Commits ?? 0;
            if (files > 0 && commits > 0)
                lines.Add($"You have {files} uncommitted {(files == 1 ? "file" : "files")} and {commits} {(commits == 1 ? "commit" : "commits")} {commitLocation}. Uncommitted and ignored files will be lost on successful removal. Commits not preserved by another ref may be lost.");
            else if (files > 0)
                lines.Add($"You have {files} uncommitted {(files == 1 ? "file" : "files")}. These will be lost if you remove the worktree.");
            else if (commits > 0)
                lines.Add($"You have {commits} {(commits == 1 ? "commit" : "commits")} {commitLocation}. Commits not preserved by another ref may be lost.");
            else
                lines.Add("This worktree has uncommitted or ignored changes that will be lost if you remove it.");
            if (Ignored is > 0)
                lines.Add($"Ignored files present: {Ignored.Value}.");
        }
        else if (State == "clean" && Files is 0 && Commits is 0)
        {
            lines.Add("No tracked uncommitted changes or new commits were detected. Ignored files are not always visible to status; keep the worktree to preserve it, or remove it to clean up.");
        }
        else
        {
            lines.Add("Worktree state is unknown (file or commit counts unavailable). Removing may discard uncommitted files or commits.");
        }
        if (BackgroundCommands > 0)
            lines.Add($"Background commands still running in this worktree: {BackgroundCommands}.");
        if (!string.IsNullOrWhiteSpace(Reason))
            lines.Add($"Note: {Reason}");
        if (!string.IsNullOrWhiteSpace(Path))
            lines.Add($"Checkout: {Path}");
        if (!string.IsNullOrWhiteSpace(ReturnTo))
            lines.Add($"Return path: {ReturnTo}");
        return string.Join("\n", lines);
    }

    public string RemoveWarning() =>
        !CanRemove ? (Reason ?? "This session cannot remove the worktree; choose Keep or Cancel.")
        : DiscardRequired || State is "changed" or "unknown" || Files is null || Commits is null
            ? "Uncommitted and ignored files will be permanently lost on successful removal. Commits not preserved by another ref may be lost. Only the original owned Git branch is eligible for deletion (after host approval)."
            : "Removes the worktree directory (and its owned Git branch when eligible) after fresh host approval.";

    public static AgentWorktreeExitPreview? FromJson(JsonNode? node)
    {
        if (node is not JsonObject o) return null;
        return new AgentWorktreeExitPreview(
            (bool?)o["active"] == true,
            (string?)o["state"] ?? "unknown",
            (bool?)o["canRemove"] == true,
            (bool?)o["discardRequired"] != false,
            (string?)o["name"],
            (string?)o["path"],
            (string?)o["branch"],
            (string?)o["backend"],
            (string?)o["returnTo"],
            (int?)o["files"],
            (int?)o["ignored"],
            (int?)o["commits"],
            (int?)o["backgroundCommands"] ?? 0,
            (string?)o["reason"],
            (string?)o["branchState"]);
    }
}

public sealed record AgentHistorySession(
    string Id,
    string Provider,
    string RecordedCwd,
    string Relation,
    string? CreatedAt,
    string? UpdatedAt,
    string? Goal,
    string? Preview,
    int MessageCount,
    string? WorktreeName,
    string? Title = null,
    string? SelectionToken = null)
{
    public string DisplayLine()
    {
        var wt = string.IsNullOrWhiteSpace(WorktreeName) ? "" : $" · worktree:{WorktreeName}";
        var snippet = string.IsNullOrWhiteSpace(Preview) ? "(no prompt)" : Preview;
        return $"{Id[..Math.Min(8, Id.Length)]} [{Relation}] ({Provider}, {MessageCount} msgs{wt}) — {Title ?? snippet}";
    }

    public static AgentHistorySession? FromJson(JsonNode? node)
    {
        if (node is not JsonObject o || (string?)o["id"] is not { Length: > 0 } id) return null;
        return new AgentHistorySession(
            id,
            (string?)o["provider"] ?? "unknown",
            (string?)o["recordedCwd"] ?? "",
            (string?)o["relation"] ?? "other",
            (string?)o["createdAt"],
            (string?)o["updatedAt"],
            (string?)o["goal"],
            (string?)o["preview"],
            (int?)o["messageCount"] ?? 0,
            (string?)o["worktree"]?["name"],
            (string?)o["title"],
            (string?)o["selectionToken"]);
    }
}

public sealed record AgentHandoffPlan(
    string Kind,
    string SessionId,
    string? RecordedCwd,
    string? Destination,
    string? Command,
    bool IsSameRepoSibling)
{
    const string ManualInstructionsHeader = "Manual instructions (not a script):";
    const string SafePowerShellCommand = "& reframe-agent.exe --provider (Read-Host 'Provider') --model (Read-Host 'Model ID') --resume (Read-Host 'Absolute original transcript path')";

    public bool IsInPlace => Kind == "inPlace";

    // Copy only our literal command, never any string extracted from the payload.
    public string? CopyablePowerShellCommand => Kind == "switchDirectory" && Command is { } text
        && text.TrimStart().StartsWith(ManualInstructionsHeader, StringComparison.Ordinal)
        && text.TrimEnd().EndsWith("\n" + SafePowerShellCommand, StringComparison.Ordinal)
        ? SafePowerShellCommand : null;

    public string FormatInertHandoff() => IsInPlace
        ? $"In-place resume available for {SessionId} in {RecordedCwd}."
        : $"Cross-project handoff (inert — no authority imported)\nDestination: {Destination}\n\n"
            + (CopyablePowerShellCommand is not null ? Command!.TrimStart() : $"Manual handoff text (not verified for copying):\n{Command}");

    public static AgentHandoffPlan? FromJson(JsonNode? node)
    {
        if (node is not JsonObject o || (string?)o["kind"] is not { Length: > 0 } kind) return null;
        return new AgentHandoffPlan(
            kind,
            (string?)o["sessionId"] ?? "",
            (string?)o["recordedCwd"],
            (string?)o["destination"],
            (string?)o["command"],
            (bool?)o["isSameRepoSibling"] == true);
    }
}

public sealed record AgentReplayMessage(string Id, string Role, string FullContent, string Preview)
{
    public string DisplayLine() => $"{Id} [{Role}] {Preview}";

    public string FormatFullReplayLine() =>
        string.IsNullOrWhiteSpace(Id) ? $"[{Role}] {FullContent}" : $"[{Role}] ({Id}) {FullContent}";

    public static IReadOnlyList<AgentReplayMessage> ParseList(JsonNode? messagesNode)
    {
        var list = new List<AgentReplayMessage>();
        if (messagesNode is not JsonArray arr) return list;
        foreach (var item in arr.OfType<JsonObject>())
        {
            var id = (string?)item["uuid"] ?? (string?)item["id"] ?? "";
            var role = (string?)item["role"] ?? "unknown";
            var content = item["content"] is JsonValue v && v.TryGetValue<string>(out var s) ? s : item["content"]?.ToJsonString() ?? "";
            var compact = content.Replace('\r', ' ').Replace('\n', ' ').Trim();
            if (compact.Length > 100) compact = compact[..100] + "…";
            list.Add(new AgentReplayMessage(id, role, content, compact));
        }
        return list;
    }

    public static string FormatFullReplay(string conversationId, JsonNode? messagesNode)
    {
        var lines = new List<string> { $"Replay {conversationId}" };
        foreach (var m in ParseList(messagesNode)) lines.Add(m.FormatFullReplayLine());
        return string.Join("\n", lines);
    }
}

public sealed record AgentMessagesPage(
    IReadOnlyList<AgentReplayMessage> Messages,
    int Total,
    int Offset,
    int Limit,
    bool Truncated)
{
    public static AgentMessagesPage FromJson(JsonNode? node)
    {
        if (node is not JsonObject o) return new AgentMessagesPage([], 0, 0, 50, false);
        var messages = AgentReplayMessage.ParseList(o["messages"]).Where(m => !string.IsNullOrWhiteSpace(m.Id)).ToList();
        var total = (int?)o["total"] ?? messages.Count;
        var offset = (int?)o["offset"] ?? 0;
        var limit = (int?)o["limit"] ?? 50;
        var truncated = (bool?)o["truncated"] == true;
        return new AgentMessagesPage(messages, total, offset, limit, truncated);
    }
}

public static class AgentWorktreeCommands
{
    public static bool IsWorktreeCommand(string text) => Matches(text, "/worktree");
    public static bool IsCdCommand(string text) => Matches(text, "/cd");
    public static bool IsExitCommand(string text) => Matches(text, "/exit") || Matches(text, "/quit");
    public static bool IsIdeOpenCommand(string text)
    {
        var trimmed = text.Trim();
        return trimmed == "/ide" || trimmed == "/ide open" || trimmed.StartsWith("/ide open ", StringComparison.Ordinal);
    }

    public static bool IsHistoryCommand(string text) =>
        Matches(text, "/sessions") || Matches(text, "/replay") || Matches(text, "/report")
        || Matches(text, "/resume") || Matches(text, "/branch") || Matches(text, "/fork");

    static bool Matches(string text, string command)
    {
        var line = text.TrimStart();
        return line.StartsWith(command, StringComparison.Ordinal)
            && (line.Length == command.Length || char.IsWhiteSpace(line[command.Length]));
    }

    public static (string Command, string Args) SplitCommand(string text)
    {
        var trimmed = text.Trim();
        var space = trimmed.IndexOfAny([' ', '\t']);
        return space < 0 ? (trimmed, "") : (trimmed[..space], trimmed[(space + 1)..].Trim());
    }

    public static string? BuildHistoryCommandArgs(string slashCommand, string args) => slashCommand switch
    {
        "/sessions" => string.IsNullOrWhiteSpace(args) ? "list" : "list " + args,
        "/replay" => string.IsNullOrWhiteSpace(args) ? null : "replay " + args,
        "/report" => string.IsNullOrWhiteSpace(args) ? null : "report " + args,
        _ => null,
    };

    /// <summary>Requires an explicit fresh status event for the same operation with State == "none".
    /// Missing reply, stale generation, recovery state, or any error must preserve the session.</summary>
    public static bool CanFinishAfterExitTurn(
        bool turnSubmitted,
        string? turnError,
        long statusSeqBefore,
        long statusSeqAfter,
        AgentWorktreeStatus? currentStatus) =>
        turnSubmitted
        && string.IsNullOrWhiteSpace(turnError)
        && statusSeqAfter > statusSeqBefore
        && currentStatus is { State: "none" };
}

public sealed record IdeEditorChoice(string Name, string Executable);

public static class AgentIdeDiscovery
{
    static readonly (string Name, string RelativePath, string ExeName)[] KnownEditors =
    [
        ("Visual Studio Code", @"Microsoft VS Code\Code.exe", "Code.exe"),
        ("Visual Studio Code (Insiders)", @"Microsoft VS Code Insiders\Code - Insiders.exe", "Code - Insiders.exe"),
        ("Cursor", @"cursor\Cursor.exe", "Cursor.exe"),
        ("Windsurf", @"Windsurf\Windsurf.exe", "Windsurf.exe"),
        ("Sublime Text", @"Sublime Text\subl.exe", "subl.exe"),
        ("Sublime Text 3", @"Sublime Text 3\subl.exe", "subl.exe"),
        ("Visual Studio 2022 Community", @"Microsoft Visual Studio\2022\Community\Common7\IDE\devenv.exe", "devenv.exe"),
        ("Visual Studio 2022 Professional", @"Microsoft Visual Studio\2022\Professional\Common7\IDE\devenv.exe", "devenv.exe"),
        ("Visual Studio 2022 Enterprise", @"Microsoft Visual Studio\2022\Enterprise\Common7\IDE\devenv.exe", "devenv.exe"),
        ("Visual Studio 2022 Preview", @"Microsoft Visual Studio\2022\Preview\Common7\IDE\devenv.exe", "devenv.exe"),
    ];

    static readonly HashSet<string> RecognizedExeNames = new(
        KnownEditors.Select(e => e.ExeName), StringComparer.OrdinalIgnoreCase);

    public static IReadOnlyList<string> DefaultTrustedRoots()
    {
        var roots = new List<string>();
        void Add(string? p) { if (!string.IsNullOrWhiteSpace(p) && Path.IsPathFullyQualified(p)) roots.Add(Path.GetFullPath(p)); }
        var localApp = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (!string.IsNullOrWhiteSpace(localApp)) Add(Path.Combine(localApp, "Programs"));
        Add(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
        Add(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86));
        return roots.Distinct(StringComparer.OrdinalIgnoreCase).ToList();
    }

    static bool DefaultIsReparsePoint(string path)
    {
        try { return (File.GetAttributes(path) & FileAttributes.ReparsePoint) != 0; }
        catch { return true; }
    }

    static bool IsUnderTrustedRoot(string fullPath, IReadOnlyList<string> trustedRoots, out string? matchedRoot)
    {
        foreach (var root in trustedRoots)
        {
            if (string.IsNullOrWhiteSpace(root) || !Path.IsPathFullyQualified(root)) continue;
            var normRoot = Path.GetFullPath(root).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar) + Path.DirectorySeparatorChar;
            if (fullPath.StartsWith(normRoot, StringComparison.OrdinalIgnoreCase))
            {
                matchedRoot = normRoot.TrimEnd(Path.DirectorySeparatorChar);
                return true;
            }
        }
        matchedRoot = null;
        return false;
    }

    static bool HasRedirectedSegment(string fullPath, string stopAtRoot, Func<string, bool> isReparsePoint)
    {
        var current = fullPath;
        while (!string.IsNullOrWhiteSpace(current))
        {
            if (isReparsePoint(current)) return true;
            if (string.Equals(current.TrimEnd(Path.DirectorySeparatorChar), stopAtRoot.TrimEnd(Path.DirectorySeparatorChar), StringComparison.OrdinalIgnoreCase))
                return false;
            var parent = Path.GetDirectoryName(current);
            if (string.IsNullOrWhiteSpace(parent) || string.Equals(parent, current, StringComparison.OrdinalIgnoreCase))
                return true;
            current = parent;
        }
        return true;
    }

    public static bool IsTrustedExecutable(
        string? path,
        IReadOnlyList<string>? trustedRoots = null,
        Func<string, bool>? fileExists = null,
        Func<string, bool>? isReparsePoint = null)
    {
        if (string.IsNullOrWhiteSpace(path) || !Path.IsPathFullyQualified(path)) return false;
        string full;
        try { full = Path.GetFullPath(path); }
        catch { return false; }
        if (!full.EndsWith(".exe", StringComparison.OrdinalIgnoreCase)) return false;
        if (!RecognizedExeNames.Contains(Path.GetFileName(full))) return false;
        var roots = trustedRoots ?? DefaultTrustedRoots();
        if (!IsUnderTrustedRoot(full, roots, out var matchedRoot) || matchedRoot is null) return false;
        if (!(fileExists ?? File.Exists)(full)) return false;
        if (HasRedirectedSegment(full, matchedRoot, isReparsePoint ?? DefaultIsReparsePoint)) return false;
        return true;
    }

    public static string? ValidateEditorRootRevalidation(string? initialRoot, string? revalidatedRoot, string? error)
    {
        if (!string.IsNullOrWhiteSpace(error)) return $"Checkout revalidation failed: {error}";
        if (string.IsNullOrWhiteSpace(initialRoot) || string.IsNullOrWhiteSpace(revalidatedRoot))
            return "Checkout revalidation returned no verified root.";
        if (!string.Equals(initialRoot, revalidatedRoot, StringComparison.OrdinalIgnoreCase))
            return $"Checkout changed during editor selection ({initialRoot} -> {revalidatedRoot}); launch refused.";
        return null;
    }

    public static IReadOnlyList<IdeEditorChoice> Discover(
        IReadOnlyList<string>? trustedRoots = null,
        Func<string, bool>? fileExists = null,
        Func<string, bool>? isReparsePoint = null)
    {
        var roots = trustedRoots ?? DefaultTrustedRoots();
        var exists = fileExists ?? File.Exists;
        var reparse = isReparsePoint ?? DefaultIsReparsePoint;
        var found = new List<IdeEditorChoice>();
        var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (var (name, relPath, _) in KnownEditors)
        {
            foreach (var root in roots)
            {
                if (string.IsNullOrWhiteSpace(root) || !Path.IsPathFullyQualified(root)) continue;
                var full = Path.GetFullPath(Path.Combine(root, relPath));
                if (IsTrustedExecutable(full, roots, exists, reparse) && seen.Add(name))
                {
                    found.Add(new IdeEditorChoice(name, full));
                    break;
                }
            }
        }
        return found;
    }
}
