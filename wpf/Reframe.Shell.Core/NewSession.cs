using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace Reframe.Shell.Core;

/// <summary>What the New Session dialog sends (src/shared/ipc.ts NewSessionRequest).</summary>
public sealed record NewSessionRequest(
    string Cwd,
    string Provider,
    string? Name = null,
    bool Worktree = false,
    string? WorktreeName = null,
    string? Model = null,
    /// <summary>null: Settings' default effort; "": the CLI's (deliberately no effort).</summary>
    string? Effort = null,
    string? PermissionMode = null,
    IReadOnlyList<string>? AddDirs = null,
    string? InitialPrompt = null,
    /// <summary>The id of the thread that opened it (open_thread), recorded as its owner.</summary>
    string? OpenedBy = null,
    /// <summary>The choices taken from the provider's defaults (<see cref="NewSession.FollowFields"/>): they follow the defaults.</summary>
    IReadOnlyList<string>? Follows = null,
    bool UseRustAgent = false);

/// <summary>The dialog's starting values for a provider (defaultsFor).</summary>
public sealed record DialogDefaults(string? Model, string? Effort, string? PermissionMode, IReadOnlyList<string> AddDirs);

/// <summary>
/// src/shared/new-session.ts, launch.ts and the session creation and restart of src/main/app.ts (createSession,
/// restartSession): what "New session" remembers per provider, the checks of its free-form fields, the record a new
/// session gets and how a restart changes it.
/// </summary>
public static partial class NewSession
{
    public static readonly IReadOnlyList<string> PermissionModes = ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"];
    public static readonly IReadOnlyList<string> EffortLevels = ["low", "medium", "high", "xhigh", "max"];
    public static readonly IReadOnlyList<string> ModelSuggestions = ["fable", "opus", "sonnet", "haiku"];
    public const int MaxAddDirs = 20;
    public const int MaxPrompt = 20_000;
    public const int MaxRecentFolders = 8;
    /// <summary>The choices a thread can take from its provider's defaults and follow (<see cref="LaunchOptions.FollowsDefaults"/>).</summary>
    public static readonly IReadOnlyList<string> FollowFields = ["model", "effort", "permissionMode"];

    // Control characters break a command line; tabs and newlines are fine in a prompt.
    [GeneratedRegex(@"[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]")]
    private static partial Regex Control();

    public static string ProviderName(string? provider) => StateValues.ProviderLabel(provider);

    static ProviderDefaults? Remembered(Preferences preferences, string provider) => preferences.ProviderDefaults?.Of(provider);

    /// <summary>The provider's defaults (Settings' "New … threads", or a profile made the default); before any were set,
    /// the older shared Settings fields (the default model is the ChatGPT route's).</summary>
    public static DialogDefaults DefaultsFor(Preferences preferences, string provider)
    {
        if (Remembered(preferences, provider) is { } r)
            return new(provider == "gemini" && r.Model is { } g ? ModelNames.GeminiFamily(g) : r.Model, r.Effort, r.PermissionMode, r.AddDirs ?? []);
        // Gemini always names its model (the family: the effort picks agy's variant).
        var model = provider switch { "chatgpt" => preferences.DefaultModel, "gemini" => ModelNames.Gemini[0], _ => null };
        return new(model, preferences.DefaultEffort, preferences.DefaultPermissionMode, []);
    }

    /// <summary>The launch profiles of <paramref name="provider"/>, in the order they were made.</summary>
    public static List<LaunchProfile> ProfilesFor(Preferences preferences, string provider) =>
        (preferences.Profiles ?? []).Where(p => p.Provider == provider).ToList();

    /// <summary>parseAddDirs: one folder per line, trimmed, empty lines and repeats dropped.</summary>
    public static List<string> ParseAddDirs(string text) =>
        Regex.Split(text, "\r?\n").Select(l => l.Trim()).Distinct().Where(l => l != "").ToList();

    /// <summary>cleanAddDirs: absolute paths only (Windows or WSL), bounded; null when none is left.</summary>
    public static List<string>? CleanAddDirs(IEnumerable<string>? value)
    {
        if (value is null) return null;
        var dirs = value.Select(d => d.Trim())
            .Where(d => d.Length <= 1024 && !Control().IsMatch(d) && !Regex.IsMatch(d, "[\r\n\t]"))
            .Where(d => Regex.IsMatch(d, @"^[a-zA-Z]:[\\/]") || d.StartsWith(@"\\", StringComparison.Ordinal) || d.StartsWith('/'))
            .Distinct().Take(MaxAddDirs).ToList();
        return dirs.Count > 0 ? dirs : null;
    }

    /// <summary>cleanPrompt: bounded, no control characters except tab and line breaks.</summary>
    public static string? CleanPrompt(string? value)
    {
        var prompt = value?.Trim();
        return !string.IsNullOrEmpty(prompt) && prompt.Length <= MaxPrompt && !Control().IsMatch(prompt) ? prompt : null;
    }

    /// <summary>rememberedDefaults: only the choices that were set.</summary>
    public static ProviderDefaults RememberedDefaults(LaunchOptions launch) => new()
    {
        Model = string.IsNullOrEmpty(launch.Model) ? null : launch.Model,
        Effort = launch.Effort is { } e && EffortLevels.Contains(e) ? e : null,
        PermissionMode = launch.PermissionMode is { } p && PermissionModes.Contains(p) ? p : null,
        AddDirs = launch.AddDirs is { Count: > 0 } dirs ? dirs : null,
    };

    /// <summary>The folder's last name (the dialog's recent-folder chips).</summary>
    public static string FolderName(string folder) => folder.Trim().Split('\\', '/').LastOrDefault(p => p != "") ?? "";

    /// <summary>The recent folders the dialog offers for <paramref name="provider"/>: none inside the other provider's
    /// workspace root.</summary>
    public static List<string> ProviderRecent(IEnumerable<string> recent, IReadOnlyDictionary<string, string> roots, string provider)
    {
        var own = Workspaces.FolderKey(roots.GetValueOrDefault(provider) ?? "");
        var others = roots.Where(r => r.Key != provider && r.Value != "").Select(r => Workspaces.FolderKey(r.Value)).Where(k => k != own).ToList();
        return recent.Where(folder =>
        {
            var key = Workspaces.FolderKey(folder);
            return others.All(other => key != other && !key.StartsWith(other + "/", StringComparison.Ordinal));
        }).ToList();
    }

    /// <summary>The workspace root of each provider (dialogDefaults' providerWorkspaceRoots).</summary>
    public static Dictionary<string, string> WorkspaceRoots(string documents) => new()
    {
        ["chatgpt"] = Path.Combine(documents, "ChatGPT"),
        ["anthropic"] = Path.Combine(documents, "Anthropic"),
        ["gemini"] = Path.Combine(documents, "Gemini"),
    };

    public sealed record CodexModel(string Id, string Label, IReadOnlyList<string> Efforts, long? Context);

    static bool IsCodexModelId(string id) =>
        id.Length <= 128 && Regex.IsMatch(id, @"\A(?:codexplan|codexspark|gpt-[0-9][a-zA-Z0-9.-]*)\z") &&
        !new[] { "-fast", "-ultrafast", "-daybreak", "-low", "-medium", "-high", "-xhigh" }
            .Any(suffix => id.EndsWith(suffix, StringComparison.OrdinalIgnoreCase));

    public static IReadOnlyList<CodexModel> ReadCodexModels(JsonArray models)
    {
        static string? Text(JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) ? Plain(text) : null;
        var result = new List<CodexModel>();
        var seen = new HashSet<string>(StringComparer.Ordinal);
        foreach (var model in models.OfType<JsonObject>())
        {
            if (Text(model["id"]) is not { } id || !IsCodexModelId(id) || !seen.Add(id)) continue;
            var efforts = (model["efforts"] as JsonArray ?? []).Select(Text).OfType<string>().Where(EffortLevels.Contains).Distinct().ToList();
            long? context = model["context"] is JsonValue number && number.TryGetValue<long>(out var size) && size > 0 ? size : null;
            result.Add(new(id, Text(model["model"]) ?? id, efforts, context));
        }
        return result;
    }

    public static string? RustAgentRequestError(NewSessionRequest request, string? wslShare = null)
    {
        if (!request.UseRustAgent) return null;
        var cwd = request.Cwd.Trim();
        if ((cwd.StartsWith('/') && !cwd.StartsWith("//", StringComparison.Ordinal)) || WslPaths.Parse(cwd, wslShare) is not null)
            return "agentWindowsOnly";
        if (Plain(request.Model) is not { } model || model.Any(c => char.IsWhiteSpace(c) || char.IsControl(c))
            || model.Equals("default", StringComparison.OrdinalIgnoreCase)
            || (request.Provider == "chatgpt" && !IsCodexModelId(model))
            || (request.Provider == "anthropic" && ModelNames.Claude.Contains(model, StringComparer.OrdinalIgnoreCase))
            || (request.Provider == "gemini" && ModelNames.StaticGemini.Concat(ModelNames.Gemini).Contains(ModelNames.GeminiFamily(model), StringComparer.OrdinalIgnoreCase)))
            return "agentModelRequired";
        return null;
    }

    /// <summary>createSession's record for a request (the folder and claude already checked).</summary>
    public static SessionRecord CreateRecord(NewSessionRequest request, Preferences preferences, string id, string claudeSessionId, double now)
    {
        var requestedEffort = request.UseRustAgent
            ? (request.Provider == "chatgpt" ? request.Effort : null)
            : (request.Effort ?? preferences.DefaultEffort);
        var effort = EffortLevels.FirstOrDefault(l => l == requestedEffort);
        return new SessionRecord
        {
            Id = id,
            ClaudeSessionId = claudeSessionId,
            Cwd = request.Cwd.Trim(),
            Name = string.IsNullOrWhiteSpace(request.Name) ? null : request.Name.Trim(),
            OpenedBy = request.OpenedBy,
            Launch = new LaunchOptions
            {
                Provider = StateValues.Providers.Contains(request.Provider) ? request.Provider : "chatgpt",
                UseRustAgent = request.UseRustAgent,
                Model = Plain(request.Model),
                Effort = effort,
                PermissionMode = request.UseRustAgent ? null : PermissionModes.FirstOrDefault(m => m == request.PermissionMode),
                Worktree = !request.UseRustAgent && request.Worktree ? true : null,
                WorktreeName = !request.UseRustAgent && request.Worktree ? Plain(request.WorktreeName) : null,
                AddDirs = request.UseRustAgent ? null : CleanAddDirs(request.AddDirs),
                InitialPrompt = CleanPrompt(request.InitialPrompt),
                FollowsDefaults = !request.UseRustAgent && request.Follows?.Where(FollowFields.Contains).Distinct().ToList() is { Count: > 0 } follows ? follows : null,
            },
            Lifecycle = "open",
            CreatedAt = now,
            LastActiveAt = now,
        };
    }

    /// <summary>createSession's state change besides the record: the folder first among the recent ones (at most 8,
    /// compared case-insensitively), and the choices remembered for the provider.</summary>
    public static void Remember(AppState state, SessionRecord record)
    {
        state.Sessions[record.Id] = record;
        var cwd = record.Cwd;
        state.RecentFolders = [cwd, .. state.RecentFolders.Where(f => !string.Equals(f, cwd, StringComparison.OrdinalIgnoreCase))];
        if (state.RecentFolders.Count > MaxRecentFolders) state.RecentFolders.RemoveRange(MaxRecentFolders, state.RecentFolders.Count - MaxRecentFolders);
        if (record.Launch.UseRustAgent) return;
        // The provider's defaults are Settings' (a new session no longer replaces them with its own choices): a session
        // before any were set leaves them as they were then, so the next one starts the same.
        var set = state.Preferences.ProviderDefaults ??= new ProviderDefaultsSet();
        if (set.Of(record.Launch.Provider) is null) set.Put(record.Launch.Provider, RememberedDefaults(record.Launch));
    }

    static string? Plain(string? value) => string.IsNullOrWhiteSpace(value) ? null : value.Trim();

    /// <summary>The choices of a new session that are the provider's defaults (an effort not chosen is the default one).</summary>
    public static List<string>? Following(DialogDefaults defaults, string? model, string? effort, string? permissionMode)
    {
        var follows = new List<string>();
        if (Plain(model) == Plain(defaults.Model)) follows.Add("model");
        if (effort is null || Plain(effort) == Plain(defaults.Effort)) follows.Add("effort");
        if (Plain(permissionMode) == Plain(defaults.PermissionMode)) follows.Add("permissionMode");
        return follows.Count > 0 ? follows : null;
    }

    /// <summary>A choice changed for this thread alone: it no longer follows the defaults.</summary>
    public static void StopFollowing(LaunchOptions launch, string field)
    {
        if (launch.FollowsDefaults is null) return;
        launch.FollowsDefaults.Remove(field);
        if (launch.FollowsDefaults.Count == 0) launch.FollowsDefaults = null;
    }

    /// <summary>The provider's defaults changed from <paramref name="before"/> to <paramref name="after"/>: the threads that
    /// follow a changed choice take the new one (at their next start); the threads changed, with the model each had.</summary>
    public static List<(SessionRecord Record, string? OldModel)> FollowDefaults(AppState state, string provider, DialogDefaults before, DialogDefaults after)
    {
        var changed = new List<(SessionRecord, string?)>();
        foreach (var record in state.Sessions.Values)
        {
            var launch = record.Launch;
            if (launch.UseRustAgent || (launch.Provider ?? "chatgpt") != provider || launch.FollowsDefaults is not { } follows) continue;
            var oldModel = launch.Model;
            var any = false;
            if (follows.Contains("model") && Plain(before.Model) != Plain(after.Model) && Plain(launch.Model) != Plain(after.Model))
            {
                launch.Model = Plain(after.Model);
                any = true;
            }
            if (follows.Contains("effort") && Plain(before.Effort) != Plain(after.Effort) && launch.Effort != Plain(after.Effort))
            {
                launch.Effort = EffortLevels.FirstOrDefault(l => l == after.Effort);
                any = true;
            }
            if (follows.Contains("permissionMode") && Plain(before.PermissionMode) != Plain(after.PermissionMode) && launch.PermissionMode != Plain(after.PermissionMode))
            {
                launch.PermissionMode = PermissionModes.FirstOrDefault(m => m == after.PermissionMode);
                any = true;
            }
            if (any) changed.Add((record, oldModel));
        }
        return changed;
    }

    /// <summary>A thread another thread asked for (its thread tools' <c>open_thread</c>, which the host tells as that
    /// session's <c>OpenThread</c> hook): what the New session dialog would ask with the provider's defaults, in the
    /// opener's folder unless another is given, its first prompt after a line saying which thread opened it and how to
    /// answer. Null when the request lacks a name, a prompt or the provider (openai or claude).</summary>
    public static NewSessionRequest? OpenedBy(JsonNode? payload, SessionRecord opener, Preferences preferences)
    {
        string? Text(string key) =>
            payload is JsonObject o && o[key] is JsonValue v && v.TryGetValue<string>(out var s) && s.Trim() is { Length: > 0 } t ? t : null;
        if (Text("name") is not { } name || Text("prompt") is not { } prompt) return null;
        // The asking thread always chooses the provider: nothing is assumed for it.
        var provider = Text("provider") switch { "claude" => "anthropic", "openai" => "chatgpt", "gemini" => "gemini", _ => null };
        if (provider is null) return null;
        var defaults = DefaultsFor(preferences, provider);
        var family = StateValues.FamilyOf(opener.Launch.Provider);
        var openerName = (string.IsNullOrWhiteSpace(opener.Name) ? opener.ClaudeName : opener.Name)?.Trim();
        var by = string.IsNullOrEmpty(openerName)
            ? $"[opened by a Reframe thread on {family}]"
            : $"[opened by the Reframe thread \"{openerName}\" on {family}; answer it with message_thread to \"{openerName}\"]";
        var effort = (Text("reasoning_effort") ?? Text("effort")) is { } asked && EffortLevels.Contains(asked) ? asked : null;
        // What the asking thread did not choose is the defaults', and follows them.
        List<string> follows = ["permissionMode"];
        if (Text("model") is null) follows.Add("model");
        if (effort is null) follows.Add("effort");
        return new NewSessionRequest(Text("folder") ?? opener.Cwd, provider, name, Model: Text("model") ?? defaults.Model,
            Effort: effort ?? defaults.Effort, PermissionMode: defaults.PermissionMode, InitialPrompt: $"{by}\n{prompt}", OpenedBy: opener.Id,
            Follows: follows);
    }

    /// <summary>restartSession: open again; a fresh start is a new, unused conversation, last used now.</summary>
    public static void Restart(SessionRecord record, bool fresh, string freshClaudeSessionId, double now)
    {
        if (fresh)
        {
            record.ClaudeSessionId = freshClaudeSessionId;
            record.Used = false;
            record.LastActiveAt = now;
        }
        record.Lifecycle = "open";
    }

    /// <summary>The model field's datalist (MODEL_SUGGESTIONS) as Chromium filters it while typing: the suggestions
    /// that contain the text (any case); none when the text is exactly the only match.</summary>
    public static List<string> MatchingModels(string text)
    {
        var typed = text.Trim();
        var matches = ModelSuggestions.Where(m => m.Contains(typed, StringComparison.OrdinalIgnoreCase)).ToList();
        return matches is [var only] && string.Equals(only, typed, StringComparison.OrdinalIgnoreCase) ? [] : matches;
    }

    /// <summary>resumeSessions (src/main/app.ts start): of the open sessions, those in a window that the host does not
    /// run any more (after a reboot, say) are resumed; those the host still runs are only attached; open ones in no
    /// window are ended. Host sessions reframe's state does not know (<paramref name="synthetic"/>) are left alone.</summary>
    public static (List<string> Resume, List<string> Ended) AtStart(IEnumerable<SessionRecord> sessions, Func<string, bool> inWindow,
        Func<string, bool> hostRuns, ISet<string> synthetic)
    {
        var resume = new List<string>();
        var ended = new List<string>();
        foreach (var record in sessions)
        {
            if (record.Lifecycle != "open" || synthetic.Contains(record.Id)) continue;
            if (!inWindow(record.Id)) ended.Add(record.Id);
            else if (!hostRuns(record.Id)) resume.Add(record.Id);
        }
        return (resume, ended);
    }
}

/// <summary>The card over a tile whose session does not run (Tile.tsx .tile-overlay-card): its text and buttons.</summary>
public sealed record TileCard(string Text, string? Primary, bool StartFresh, string Close)
{
    /// <summary>Errors a start can end in (tile.error.*).</summary>
    public static readonly IReadOnlyList<string> Errors =
        ["resumeFailed", "transcriptMissing", "claudeNotFound", "spawnFailed", "folderMissing", "hostCrashed", "runningElsewhere", "olderHost"];

    public static TileCard For(string? error, string? wslDistro)
    {
        var text = error == "claudeNotFound" && wslDistro is not null
            ? Strings.T("error.claudeNotFoundInWsl", ("distro", wslDistro))
            : error is not null ? Strings.T($"tile.error.{error}") : Strings.T("tile.ended");
        if (error == "claudeNotFound" && wslDistro is null) text += " " + Strings.T("error.claudeOnlyInWsl");
        string? primary = error is "transcriptMissing" or "folderMissing" ? null
            : error is "runningElsewhere" or "olderHost" ? Strings.T("takeover.confirm") : Strings.T("tile.resume");
        // A fresh start is for a session whose history is the trouble, not for one its host lost.
        var fresh = error is not null && error is not ("folderMissing" or "hostCrashed" or "runningElsewhere" or "olderHost");
        return new TileCard(text, primary, fresh, Strings.T("tile.close"));
    }
}

/// <summary>
/// The <c>launch.spawnPlan</c> request (launch version 2, src/main/claude/spawn-plan.ts) the shell starts a session
/// with, and its answer.
/// </summary>
public static class SpawnPlans
{
    public sealed record Hooks(int Port, string Token);

    /// <summary>A spawnPlan answer: ok with the spawn, or the error the tile shows. Files: what the session needs written
    /// before it starts besides the settings file (a Gemini thread's hooks and thread tools).</summary>
    public sealed record Plan(bool Ok, string? Error, string Mode, string File, JsonNode? Args, string Cwd, JsonObject Env,
        string? SettingsFile, string? SettingsContent, JsonObject Meta, IReadOnlyList<string> Warnings,
        IReadOnlyList<(string File, string Content)> Files);

    public static JsonObject Input(SessionRecord record, string mode, string? freshClaudeSessionId, IReadOnlyDictionary<string, string> env,
        string claudeHome, string settingsDir, Hooks hooks, string? claudeBin, string? adoption, bool captureStatusLine, JsonObject? wsl, bool? browser = null, string? fallbackModel = null)
    {
        var launch = new JsonObject();
        void Put(string key, JsonNode? value)
        {
            if (value is not null) launch[key] = value;
        }
        // gemini: the host plans Google's Antigravity CLI (agy) instead of Claude Code.
        Put("provider", record.Launch.Provider);
        // A thread without a stored model starts with its provider's saved default (else the spawn plan's own fallback).
        Put("model", record.Launch.Model is { Length: > 0 } stored ? stored : fallbackModel);
        Put("effort", record.Launch.Effort);
        Put("permissionMode", record.Launch.PermissionMode);
        Put("worktree", record.Launch.Worktree);
        Put("worktreeName", record.Launch.WorktreeName);
        Put("worktreeCreated", record.Launch.WorktreeCreated);
        if (record.Launch.AddDirs is { Count: > 0 } dirs) launch["addDirs"] = new JsonArray([.. dirs.Select(d => (JsonNode?)d)]);
        // agy takes a first prompt before its MCP servers are up, so that turn would run without Reframe's thread
        // tools: the shell types a Gemini thread's first prompt itself once the tools are listed (FirstPrompts).
        if (record.Launch.Provider != "gemini") Put("initialPrompt", record.Launch.InitialPrompt);
        // Claude in Chrome: the spawn plan adds --chrome or --no-chrome; absent leaves it to the CLI.
        if (browser is { } chrome) launch["chrome"] = chrome;
        var session = new JsonObject
        {
            ["id"] = record.Id, ["claudeSessionId"] = record.ClaudeSessionId, ["cwd"] = record.Cwd, ["launch"] = launch,
        };
        if (record.Name is not null) session["name"] = record.Name;
        if (record.HasClaudeName) session["claudeName"] = record.ClaudeName;
        if (record.Used is { } used) session["used"] = used;
        var envObject = new JsonObject();
        foreach (var (key, value) in env) envObject[key] = value;
        var input = new JsonObject
        {
            ["session"] = session, ["mode"] = mode, ["env"] = envObject, ["claudeHome"] = claudeHome, ["settingsDir"] = settingsDir,
            ["hooks"] = new JsonObject { ["port"] = hooks.Port, ["token"] = hooks.Token }, ["captureStatusLine"] = captureStatusLine,
        };
        if (freshClaudeSessionId is not null) input["freshClaudeSessionId"] = freshClaudeSessionId;
        if (!string.IsNullOrEmpty(claudeBin)) input["claudeBin"] = claudeBin;
        if (!string.IsNullOrEmpty(adoption)) input["adoption"] = adoption;
        if (wsl is not null) input["wsl"] = wsl;
        // A ChatGPT thread's opus/sonnet/haiku aliases follow the proxy's newest models (spawn_plan's tier_env).
        if (record.Launch.Provider is null or "chatgpt" && ModelCatalog.Current is { OpenAi.Count: > 0 } catalog
            && ModelCatalog.TierModels(catalog.OpenAi) is { Count: > 0 } tiers)
            input["tierModels"] = new JsonObject([.. tiers.Select(t => KeyValuePair.Create(t.Key, (JsonNode?)t.Value))]);
        return input;
    }

    public static Plan Parse(JsonNode? answer)
    {
        var o = answer as JsonObject ?? throw new FormatException("spawnPlan answered no object");
        var warnings = (o["warnings"] as JsonArray ?? []).Select(w => (string?)w ?? "").ToList();
        if ((bool?)o["ok"] != true)
            return new Plan(false, (string?)o["error"] ?? "spawnFailed", "", "", null, "", [], null, null, [], warnings, []);
        var files = (o["files"] as JsonArray ?? []).OfType<JsonObject>()
            .Select(f => ((string?)f["file"] ?? "", (string?)f["content"] ?? "")).Where(f => f.Item1 != "").ToList();
        return new Plan(true, null, (string?)o["mode"] ?? "new", (string?)o["file"] ?? "", o["args"]?.DeepClone(), (string?)o["cwd"] ?? "",
            o["env"]?.DeepClone() as JsonObject ?? [], (string?)o["settings"]?["file"], (string?)o["settings"]?["content"],
            o["meta"]?.DeepClone() as JsonObject ?? [], warnings, files);
    }

    /// <summary>The host's <c>spawn</c> request for a plan (120×32, as SessionManager starts them).</summary>
    public static JsonObject Spawn(string sessionId, int instance, Plan plan) => new()
    {
        ["type"] = "spawn", ["sessionId"] = sessionId, ["instance"] = instance, ["file"] = plan.File, ["args"] = plan.Args?.DeepClone(),
        ["cwd"] = plan.Cwd, ["env"] = plan.Env.DeepClone(), ["cols"] = 120, ["rows"] = 32, ["meta"] = plan.Meta.DeepClone(),
    };
}
