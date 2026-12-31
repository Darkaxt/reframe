using System.IO;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed class AgentSubmission
{
    public bool Pending { get; set; }
}

sealed partial class ShellController
{
    // The host serializes turns per instance and filters stale events by turn identity.
    // Bind only on actual submission, not while waiting for an earlier turn or input guard.
    readonly Dictionary<(string Id, int Instance), AgentSubmission> agentTurns = [];

    AgentSubmission BeginAgentTurn(string id, int instance, AgentSubmission? submission)
    {
        FinishAgentTurn(id, instance);
        var turn = submission ?? new AgentSubmission();
        turn.Pending = true;
        return agentTurns[(id, instance)] = turn;
    }

    void FinishAgentTurn(string id, int instance)
    {
        if (agentTurns.Remove((id, instance), out var turn)) turn.Pending = false;
        agentDelivery.Cancel(id, instance, AgentSubmitOutcome.Failed);
    }

    readonly Dictionary<string, ContextFill> agentContexts = [];
    public ContextFill? AgentContext(string id) => agentContexts.GetValueOrDefault(id);

    void AgentMetrics(string id, JsonObject data)
    {
        if (data.ContainsKey("worktree")) UpdateAgentWorktree(id, data["worktree"]);
        if ((string?)data["model"] is not { Length: > 0 } model) return;
        modelsInUse[id] = new ModelInUse(model, (string?)data["effort"]);
        if ((long?)data["inputTokens"] is > 0 and { } tokens)
            agentContexts[id] = new ContextFill(tokens, (long?)data["window"], null);
        else agentContexts.Remove(id);
        foreach (var window in windows.Values) window.ModelChanged(id);
    }

    readonly Dictionary<string, string> languageNotices = [];
    readonly Dictionary<string, string> planNotices = [];
    async Task ExpireLanguageNotice(string id, string notice, int seconds)
    {
        await Task.Delay(TimeSpan.FromSeconds(seconds));
        if (ReferenceEquals(languageNotices.GetValueOrDefault(id), notice)) languageNotices.Remove(id);
    }
    readonly Dictionary<string, string> searchProgress = [];
    readonly Dictionary<string, string> agentPreviews = [];
    readonly Dictionary<string, string> jobNotices = [];
    readonly Dictionary<string, string> taskWaits = [];
    readonly Dictionary<string, string> jobResults = [];
    internal static bool IsJobCommand(string text) => text == "/jobs" || text.StartsWith("/jobs ", StringComparison.Ordinal);
    public string AgentPreview(string sessionId)
    {
        var preview = agentPreviews.GetValueOrDefault(sessionId, "");
        planNotices.TryGetValue(sessionId, out var planNotice);
        if (languageNotices.TryGetValue(sessionId, out var language)) preview += "\n" + language;
        if (searchProgress.TryGetValue(sessionId, out var progress)) preview += "\n" + progress;
        if (taskWaits.TryGetValue(sessionId, out var waiting)) preview += "\n" + waiting;
        if (jobResults.TryGetValue(sessionId, out var output)) preview += "\n" + output;
        var resourcePreview = FormatAgentResourcePreview(sessionId);
        if (resourcePreview.Length > 0) preview += "\n" + resourcePreview;
        jobNotices.TryGetValue(sessionId, out var jobNotice);
        return Notifications.AgentPreview(preview, planNotice, jobNotice);
    }
    public static string AgentPath(string conversation) => Path.Combine(App.ProfileDir, "agent-sessions", Guid.Parse(conversation).ToString() + ".jsonl");

    public async Task<JsonArray?> AgentCatalogAsync()
    {
        if (Connection is not { IsOpen: true, IsObserver: false } connection) return null;
        try
        {
            var models = await connection.CallAsync("agent", "models");
            return ReferenceEquals(connection, Connection) && connection.IsOpen ? models as JsonArray : null;
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            Log($"Agent catalog unavailable: {e.Message}");
            return null;
        }
    }

    static JsonObject AgentRequest(SessionRecord record, int instance) => new()
    {
        ["sessionId"] = record.Id, ["instance"] = instance, ["conversation"] = record.ClaudeSessionId,
        ["profile"] = App.ProfileDir, ["cwd"] = record.Cwd, ["model"] = record.Launch.Model,
        ["provider"] = record.Launch.Provider, ["effort"] = record.Launch.Effort,
    };

    void AgentStatus(SessionRecord record, int instance, string status)
    {
        var id = record.Id;
        if (HostSessions.GetValueOrDefault(id)?.Instance != instance) return;
        HostStatus[id] = new SessionStatus(id, instance, status, record.Name, record.ClaudeSessionId, record.Cwd, null);
        TaskActivityChanged(id);
        ReportStatusChanged(id);
        WakeupStatusChanged(id);
        foreach (var window in windows.Values) window.HostStatusChanged(id);
        RefreshTray();
    }

    async Task<bool> OpenAgentAsync(SessionRecord record, bool resume, bool freshOriginal = false)
    {
        if (Connection is not { IsOpen: true, IsObserver: false } connection) throw new IOException("No agent host");
        var instance = ++instances;
        var request = AgentRequest(record, instance);
        if (freshOriginal) request.Remove("conversation");
        else request["resume"] = resume;
        // Only a definitive lock refusal is retryable. Retirement is off the pipe router.
        JsonNode? status;
        var deadline = Environment.TickCount64 + 5500;
        for (;;)
        {
            try { status = await connection.CallAsync("agent", freshOriginal ? "openFresh" : "open", request.DeepClone().AsObject()); break; }
            catch (HostServiceException e) when (resume && e.Message == "Session is in use" && Environment.TickCount64 < deadline)
            {
                await Task.Delay(75);
                if (Quitting || !ReferenceEquals(connection, Connection) || !connection.IsOpen || HostSessions.ContainsKey(record.Id)) throw;
            }
        }
        if (!ReferenceEquals(connection, Connection) || !connection.IsOpen || Quitting) throw new IOException("Host disconnected");
        if (freshOriginal) AdoptFreshAgentConversation(record, status);
        HostSessions[record.Id] = new HostSession(record.Id, instance, 0, null, null, record.ClaudeSessionId);
        endedAt.Remove(record.Id);
        startErrors.Remove(record.Id);
        agentPreviews.Remove(record.Id);
        planNotices.Remove(record.Id);
        jobNotices.Remove(record.Id);
        taskWaits.Remove(record.Id);
        jobResults.Remove(record.Id);
        ClearAgentResourceState(record.Id, instance);
        ClearAgentWorktreeState(record.Id);
        if (status is JsonObject metrics) AgentMetrics(record.Id, metrics);
        AgentStatus(record, instance, "idle");
        var pendingStage = (bool?)status?["stagePending"] == true;
        if (resume && pendingStage) await BindAgentStageAsync(record, connection, instance);
        return pendingStage;
    }

    internal static void AdoptFreshAgentConversation(SessionRecord record, JsonNode? status)
    {
        var conversation = (string?)status?["conversation"];
        if (!Guid.TryParseExact(conversation, "D", out _)) throw new IOException("Missing host conversation identity");
        record.ClaudeSessionId = conversation!;
    }

    internal static async Task RememberFreshAgentAsync(AppState state, SessionRecord record,
        Func<Task<bool>> open, Func<Task> bind)
    {
        var pendingStage = await open();
        NewSession.Remember(state, record);
        if (pendingStage) await bind();
    }

    Task BindAgentStageAsync(SessionRecord record, HostConnection connection, int instance)
    {
        if (!ReferenceEquals(connection, Connection) || !Writable || Quitting
            || HostSessions.GetValueOrDefault(record.Id)?.Instance != instance) return Task.CompletedTask;
        return PublishAndBindStageAsync(WriteThreadMap,
            () => connection.CallAsync("agent", "bindStage", AgentRequest(record, instance)), Log);
    }

    internal static async Task PublishAndBindStageAsync(Func<bool> publish, Func<Task<JsonNode?>> bind, Action<string> log)
    {
        if (!publish())
        {
            log("Stage binding unavailable: the thread roster could not be published");
            return;
        }
        try
        {
            var result = await bind();
            if ((bool?)result?["available"] != true)
                log($"Stage binding unavailable: {(string?)result?["error"]}");
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            log($"Stage binding unavailable: {e.Message}");
        }
    }

    readonly Dictionary<(string Id, int Instance), (Action Close, TaskCompletionSource Done)> languageOffers = [];
    static bool IsLocalAgentCommand(string text) => AgentSearch.IsCommand(text) || AgentLanguage.IsCommand(text)
        || AgentWorktreeCommands.IsWorktreeCommand(text) || AgentWorktreeCommands.IsCdCommand(text)
        || IsStageCommand(text)
        || text.Trim() is "/plan" or "/clear" || text.TrimStart().StartsWith("/plan ", StringComparison.Ordinal);

    static bool IsStageCommand(string text)
    {
        var command = text.AsSpan().TrimStart();
        return command.StartsWith("/stage", StringComparison.Ordinal)
            && (command.Length == 6 || char.IsWhiteSpace(command[6]));
    }

    async Task<bool> WaitForAgentOfferAsync(string sessionId)
    {
        if (HostSessions.TryGetValue(sessionId, out var current) && languageOffers.TryGetValue((sessionId, current.Instance), out var offer))
        {
            offer.Close();
            try { await offer.Done.Task.WaitAsync(TimeSpan.FromSeconds(31)); }
            catch (TimeoutException) { return false; }
            if (HostSessions.GetValueOrDefault(sessionId)?.Instance != current.Instance || !Writable || Quitting) return false;
        }
        return true;
    }

    public async Task<bool> SendAgentAsync(string sessionId, string text, byte[][]? images = null, AgentSubmission? submission = null)
    {
        if (!await WaitForAgentOfferAsync(sessionId)) return false;
        if (images is null && AgentWorktreeCommands.IsExitCommand(text))
        {
            if (!Writable || Quitting) return false;
            var windowId = State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, sessionId))?.Id ?? State.Windows.FirstOrDefault()?.Id;
            if (windowId is null) return false;
            await RequestEndSessionAsync(windowId, sessionId);
            return true;
        }
        if (images is null && AgentWorktreeCommands.IsIdeOpenCommand(text))
        {
            if (!Writable || Quitting || !State.Sessions.TryGetValue(sessionId, out var ideRecord) || !ideRecord.Launch.UseRustAgent
                || !HostSessions.TryGetValue(sessionId, out var ideHost)) return false;
            return await OpenAgentIdeAsync(ideRecord, ideHost.Instance);
        }
        if (images is null && AgentWorktreeCommands.IsHistoryCommand(text))
        {
            if (!Writable || Quitting || !State.Sessions.TryGetValue(sessionId, out var histRecord) || !histRecord.Launch.UseRustAgent
                || !HostSessions.TryGetValue(sessionId, out var histHost)) return false;
            return await HandleAgentHistoryCommandAsync(histRecord, histHost.Instance, text);
        }
        if (IsLocalAgentCommand(text))
            return images is null && Writable && State.Sessions.TryGetValue(sessionId, out var agent) && agent.Launch.UseRustAgent
                && await SubmitAgentAsync(agent, text, localCommand: true, interactive: true, submission: submission);
        if (images is not null || !IsJobCommand(text)) return await SendChatMessageAsync(sessionId, text, null, images, submission);
        if (!HostSessions.TryGetValue(sessionId, out var host))
        {
            jobResults[sessionId] = "No background commands: the chat is not open";
            return true;
        }
        if (!Writable || Quitting || Connection is not { IsOpen: true, IsObserver: false } connection) return false;
        var request = new JsonObject { ["sessionId"] = sessionId, ["instance"] = host.Instance, ["args"] = text[5..] };
        string result;
        try { result = (string?)await connection.CallAsync("agent", "jobs", request) ?? "No result"; }
        catch (Exception e) when (e is IOException or HostServiceException) { result = "Job control: " + e.Message; }
        if (ReferenceEquals(connection, Connection) && HostSessions.GetValueOrDefault(sessionId)?.Instance == host.Instance)
            jobResults[sessionId] = result;
        return true;
    }

    async Task<string> ChangeAgentModelAsync(SessionRecord record, string? model, string? effort, string? asker = null)
    {
        if (!Writable || Connection is not { IsOpen: true, IsObserver: false } connection) return "not changed: no writable host";
        if (string.IsNullOrWhiteSpace(model) && string.IsNullOrWhiteSpace(effort)) return "not changed: specify model or effort";
        var launch = record.Launch;
        var before = (launch.Provider, launch.Model, launch.Effort);
        var next = model?.Trim() ?? launch.Model;
        var level = effort?.Trim() switch { "default" => null, null => model is null ? launch.Effort : null, var value => value };
        if (level is not null && !NewSession.EffortLevels.Contains(level)) return "not changed: unsupported effort";
        var provider = launch.Provider ?? "chatgpt";
        if (NewSession.RustAgentRequestError(new NewSessionRequest(record.Cwd, provider, Model: next, UseRustAgent: true)) is not null)
            return "not changed: use an exact direct provider model or Codex alias";
        try
        {
            var result = await connection.CallAsync("agent", "resolve", new JsonObject { ["provider"] = provider, ["model"] = next, ["effort"] = level });
            if (result is not JsonObject resolved || (string?)resolved["model"] is not { Length: > 0 } wire)
                return "not changed: invalid host response";
            if (!ReferenceEquals(connection, Connection) || !connection.IsOpen || !Writable || Quitting
                || !ReferenceEquals(State.Sessions.GetValueOrDefault(record.Id), record) || !ReferenceEquals(record.Launch, launch)
                || !launch.UseRustAgent || before != (launch.Provider, launch.Model, launch.Effort)
                || asker is not null && !ThreadGoals.MaySet(asker, record, State.Preferences.ManagerThread))
                return "not changed: session changed during validation";
            if (!agentSettingsChanging.Add(record.Id)) return "not changed: another change is being applied";
            string? refused;
            try { refused = await AgentSettingsChange.ApplyAsync(launch, next, level, () => DiscardAgentResourcesAsync(record, connection)); }
            finally { agentSettingsChanging.Remove(record.Id); }
            Save();
            if (refused is not null) return refused;
            if (StatusOf(record.Id) == "idle") modelsInUse[record.Id] = new ModelInUse(wire, (string?)resolved["effort"]);
            HeaderChanged(record.Id);
            return $"next turn: {wire}, {(string?)resolved["effort"] ?? "provider default"} effort";
        }
        catch (Exception e) when (e is IOException or HostServiceException) { return "not changed: " + e.Message; }
    }

    async Task<bool> SubmitAgentAsync(SessionRecord record, string text, byte[][]? images = null, bool localCommand = false, bool interactive = false, AgentSubmission? submission = null) =>
        await SubmitAgentWithOutcomeAsync(record, text, images, localCommand, interactive, submission) == AgentSubmitOutcome.Accepted;

    async Task<AgentSubmitOutcome> SubmitAgentWithOutcomeAsync(SessionRecord record, string text, byte[][]? images = null, bool localCommand = false, bool interactive = false, AgentSubmission? submission = null)
    {
        if (!localCommand && IsLocalAgentCommand(text)) return AgentSubmitOutcome.Failed;
        if (images is not null && text.TrimStart().StartsWith('/')) return AgentSubmitOutcome.Failed;
        var id = record.Id;
        if (!interactive && exitInProgress.Contains(id)) return AgentSubmitOutcome.Failed;
        if (Quitting || Connection is not { IsOpen: true, IsObserver: false } connection || !HostSessions.TryGetValue(id, out var host) || StatusOf(id) != "idle") return AgentSubmitOutcome.Failed;
        if (text.Trim().Split(' ', 2) is ["/model" or "/effort", var value] control)
        {
            if (!interactive) return AgentSubmitOutcome.Failed;
            var changeModel = control[0] == "/model";
            var result = await ChangeAgentModelAsync(record, changeModel ? value : null, changeModel ? null : value);
            // As in the recovery console, the user's own command uses up a preparation even when it is refused.
            if (interactive && result.StartsWith("not changed", StringComparison.Ordinal)
                && await DiscardAgentResourcesAsync(record, connection) is { } held)
                result += "\nPrepared MCP resources could not be released: " + held;
            if (HostSessions.GetValueOrDefault(id)?.Instance == host.Instance) agentPreviews[id] = result;
            return AgentSubmitOutcome.Accepted; // Consumed locally, including an explicit refusal. Never queue a retry.
        }
        var request = AgentRequest(record, host.Instance);
        request["text"] = text;
        request["interactive"] = interactive;
        if (images is not null)
        {
            var encoded = new JsonArray();
            foreach (var image in images) encoded.Add(Convert.ToBase64String(image));
            request["images"] = encoded;
        }
        var prevPreview = agentPreviews.GetValueOrDefault(id);
        var prevPlan = planNotices.GetValueOrDefault(id);
        var prevSearch = searchProgress.GetValueOrDefault(id);
        var prevJobNotice = jobNotices.GetValueOrDefault(id);
        var prevJobResult = jobResults.GetValueOrDefault(id);
        if (interactive)
        {
            agentPreviews.Remove(id);
            planNotices.Remove(id);
            searchProgress.Remove(id);
            jobNotices.Remove(id);
            jobResults.Remove(id);
            ClearAgentTurnResourceNotices(id);
        }
        // Reserve turn and busy status before await for both interactive and unattended submits so no second submission
        // can race in and replace BeginAgentTurn, and a fast `done` event before the RPC reply is never overwritten.
        var turn = BeginAgentTurn(id, host.Instance, submission);
        BeginAgentResourceTurn(id, text);
        var admission = interactive ? null : agentDelivery.Begin(id, host.Instance);
        AgentStatus(record, host.Instance, "busy");
        var discards = agentResourceDiscards.GetValueOrDefault(id);
        try
        {
            var response = await connection.CallAsync("agent", "submit", request);
            var stillActiveTurn = ReferenceEquals(connection, Connection)
                && HostSessions.GetValueOrDefault(id)?.Instance == host.Instance
                && ReferenceEquals(agentTurns.GetValueOrDefault((id, host.Instance)), turn);
            if (response is JsonObject obj && (bool?)obj["preparedWaiting"] == true)
            {
                if (stillActiveTurn)
                {
                    agentDelivery.Cancel(id, host.Instance, AgentSubmitOutcome.PreparedWaiting);
                    FinishAgentTurn(id, host.Instance);
                    MarkAgentPreparedWaiting(id, host.Instance);
                    AgentStatus(record, host.Instance, "idle");
                    // Released while this answer was under way: no further signal would end the wait.
                    if (agentResourceDiscards.GetValueOrDefault(id) != discards) ReleasePreparedWait(id, host.Instance);
                }
                return AgentSubmitOutcome.PreparedWaiting;
            }
            if (admission is not null)
            {
                var outcome = await admission;
                if (outcome != AgentSubmitOutcome.Accepted) return outcome;
                stillActiveTurn = ReferenceEquals(connection, Connection)
                    && HostSessions.GetValueOrDefault(id)?.Instance == host.Instance
                    && ReferenceEquals(agentTurns.GetValueOrDefault((id, host.Instance)), turn);
            }
            if (!interactive && stillActiveTurn)
            {
                agentPreviews.Remove(id);
                planNotices.Remove(id);
                searchProgress.Remove(id);
                jobNotices.Remove(id);
                jobResults.Remove(id);
                ClearAgentTurnResourceNotices(id);
            }
            record.Used = true;
            record.LastActiveAt = Now();
            Save();
            return AgentSubmitOutcome.Accepted;
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            if (!ReferenceEquals(connection, Connection) || HostSessions.GetValueOrDefault(id)?.Instance != host.Instance ||
                !ReferenceEquals(agentTurns.GetValueOrDefault((id, host.Instance)), turn)) return AgentSubmitOutcome.Failed;
            FinishAgentTurn(id, host.Instance);
            if (prevPreview is not null) agentPreviews[id] = prevPreview;
            if (prevPlan is not null) planNotices[id] = prevPlan;
            if (prevSearch is not null) searchProgress[id] = prevSearch;
            if (prevJobNotice is not null) jobNotices[id] = prevJobNotice;
            if (prevJobResult is not null) jobResults[id] = prevJobResult;
            agentPreviews[id] = "Submission could not be confirmed. Check the transcript before retrying. " + e.Message;
            AgentStatus(record, host.Instance, "idle");
            return AgentSubmitOutcome.Failed;
        }
    }

    readonly Dictionary<(string Id, int Instance), (Window Dialog, HostConnection? Owner, long? Token)> interviews = [];

    void RetireAgents(HostConnection owner)
    {
        if (ReferenceEquals(owner, Connection))
            DisconnectPrimaryAgents();
        foreach (var (key, pending) in interviews.ToArray())
            if (ReferenceEquals(pending.Owner, owner) && ReferenceEquals(interviews.GetValueOrDefault(key).Dialog, pending.Dialog))
                CloseInterview(key.Id, key.Instance);
    }

    // Unlike a PTY, a Rust agent cannot outlive its primary connection. Update the
    // existing tile rather than rebuilding it: its composer can hold an unsent draft.
    void DisconnectPrimaryAgents()
    {
        foreach (var (id, host) in HostSessions.ToArray())
        {
            if (olderHosts.ContainsKey(id) || State.Sessions.GetValueOrDefault(id)?.Launch.UseRustAgent != true ||
                HostSessions.GetValueOrDefault(id)?.Instance != host.Instance) continue;
            HostSessions.Remove(id);
            HostStatus.Remove(id);
            FinishAgentTurn(id, host.Instance);
            ClearAgentWorktreeState(id, host.Instance);
            taskWaits.Remove(id);
            searchProgress.Remove(id);
            ClearAgentResourceState(id, host.Instance);
            agentPreviews[id] = "Agent disconnected. Check the transcript before resuming.";
            if (languageOffers.Remove((id, host.Instance), out var offer)) { offer.Close(); offer.Done.TrySetResult(); }
            foreach (var window in windows.Values) window.HostStatusChanged(id);
        }
        RefreshTray();
    }

    void CloseInterview(string id, int instance)
    {
        if (interviews.Remove((id, instance), out var window)) window.Dialog.Close();
    }

    void ShowInterview(SessionRecord record, int instance, JsonObject data)
    {
        var id = record.Id;
        var key = (id, instance);
        var connection = Connection;
        var token = (long?)data["token"];
        var plan = (string?)data["kind"] == "plan_review";
        CloseInterview(id, instance);
        AgentStatus(record, instance, "waiting");
        Window? dialog = null;
        bool dispatched = false;
        bool Current() => !Quitting && connection is { IsOpen: true } && ReferenceEquals(Connection, connection) && HostSessions.GetValueOrDefault(id)?.Instance == instance;
        void Reply(JsonObject? response)
        {
            if (dialog != null && (!ReferenceEquals(interviews.GetValueOrDefault(key).Dialog, dialog) || !interviews.Remove(key))) return;
            if (!Current()) return;
            if (dispatched) { _ = ControlAgentAsync(id, "cancelReview", new JsonObject { ["token"] = token }); return; }
            if (StatusOf(id) != "waiting") return;
            AgentStatus(record, instance, "busy");
            _ = ControlAgentAsync(id, plan ? "review" : "respond", new JsonObject { ["token"] = token, ["responses"] = Writable ? response : null });
        }
        if (!Writable || Quitting || data["view"] is not JsonObject view || windows.Values.FirstOrDefault(w => w.IsVisible) is not { } owner)
        {
            Reply(null);
            return;
        }
        try
        {
            void SendAudit()
            {
                if (dispatched || !Current() || !Writable || StatusOf(id) != "waiting" ||
                    !ReferenceEquals(interviews.GetValueOrDefault(key).Dialog, dialog)) return;
                dispatched = true;
                AgentStatus(record, instance, "busy");
                _ = ControlAgentAsync(id, "review", new JsonObject { ["token"] = token,
                    ["responses"] = new JsonObject { ["outcome"] = "send" } });
            }
            dialog = plan ? AgentPlanReview.Create(owner, Label(record), view, Reply, SendAudit) : AgentQuestions.Create(owner, Label(record), view, Reply);
            interviews[key] = (dialog, connection, token);
            if (plan && (string?)view["action"] == "audit-preview" && (bool?)view["automatic"] == true)
                dialog.ContentRendered += (_, _) => SendAudit();
            dialog.Show();
        }
        catch (Exception ex) when (ex is InvalidOperationException or ArgumentException or FormatException)
        {
            Log($"Cannot display interview: {ex.Message}");
            Reply(null);
        }
    }

    public void StopAgent(string sessionId)
    {
        if (HostSessions.TryGetValue(sessionId, out var host)) CloseInterview(sessionId, host.Instance);
        _ = ControlAgentAsync(sessionId, "cancel", new JsonObject());
    }

    async Task ControlAgentAsync(string id, string method, JsonObject request)
    {
        if (Connection is not { IsOpen: true } connection || !HostSessions.TryGetValue(id, out var host)) return;
        request["sessionId"] = id;
        request["instance"] = host.Instance;
        try { await connection.CallAsync("agent", method, request); }
        catch (Exception e) when (e is IOException or HostServiceException) { Log($"Agent {method}: {e.Message}"); }
    }

    async Task ExpireOfferAsync(string id, int instance, TaskCompletionSource done)
    {
        await Task.WhenAny(done.Task, Task.Delay(TimeSpan.FromSeconds(31)));
        if (languageOffers.TryGetValue((id, instance), out var active) && ReferenceEquals(active.Done, done))
        {
            languageOffers.Remove((id, instance));
            active.Close();
            done.TrySetResult();
        }
    }

    void AgentEvent(string id, int instance, JsonObject data)
    {
        if (HostSessions.GetValueOrDefault(id)?.Instance != instance || !State.Sessions.TryGetValue(id, out var record) || !record.Launch.UseRustAgent) return;
        switch ((string?)data["kind"])
        {
            case "status":
                AgentMetrics(id, data);
                break;
            case "exitPreview":
                CompleteExitPreviewEvent(id, instance, data);
                break;
            case "history":
                CompleteHistoryEvent(id, instance, data);
                break;
            case "switched":
                HandleAgentSwitchedEvent(record, instance, data);
                break;
            case "thread":
                HostEventReceived(new JsonObject { ["type"] = "hook", ["message"] = new JsonObject
                {
                    ["sessionId"] = id, ["event"] = "OpenThread", ["payload"] = data["payload"]?.DeepClone(),
                }});
                break;
            case "task_wait":
                taskWaits[id] = "Waiting for background job " + (string?)data["task_id"] + "…";
                break;
            case "task_wait_end":
                taskWaits.Remove(id);
                break;
            case "job":
                if ((string?)data["text"] is { } notice)
                {
                    var lines = jobNotices.GetValueOrDefault(id, "").Split('\n', StringSplitOptions.RemoveEmptyEntries);
                    jobNotices[id] = string.Join("\n", lines.TakeLast(15).Append(notice + ". Use /jobs ID for output."));
                    if (Notifications.JobDone(StatusOf(id), (bool?)data["terminal"])) Notify(id, "done");
                }
                break;
            case "delta":
                var text = agentPreviews.GetValueOrDefault(id, "") + (string?)data["text"];
                agentPreviews[id] = text.Length <= 8192 ? text : text[^8192..];
                break;
            case "search":
                var search = searchProgress.GetValueOrDefault(id, "") + (string?)data["text"] + "\n";
                searchProgress[id] = search.Length <= 8192 ? search : search[^8192..];
                break;
            case "plan_notice":
                if ((string?)data["text"] is { } planNotice) planNotices[id] = planNotice;
                break;
            case "lsp_notice":
                if ((string?)data["text"] is { } languageText)
                {
                    languageNotices[id] = languageText;
                    _ = ExpireLanguageNotice(id, languageText, Math.Clamp((int?)data["seconds"] ?? 8, 1, 30));
                }
                break;
            case "lsp_setup":
            case "search_setup":
                AgentStatus(record, instance, "waiting");
                var setup = new JsonObject { ["token"] = (long?)data["token"] };
                void RespondSetup(JsonNode? response)
                {
                    if (Quitting || HostSessions.GetValueOrDefault(id)?.Instance != instance || StatusOf(id) != "waiting") return;
                    setup["responses"] = Writable ? response : null;
                    AgentStatus(record, instance, "busy");
                    _ = ControlAgentAsync(id, "respond", setup);
                }
                if (Quitting || !Writable || data["view"] is not JsonObject view || windows.Values.FirstOrDefault(w => w.IsVisible) is not { } parent)
                    RespondSetup(null);
                else if ((string?)data["kind"] != "lsp_setup") RespondSetup(AgentSearch.Show(parent, Label(record), view));
                else if ((string?)view["kind"] == "recommend")
                {
                    var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
                    var close = AgentLanguage.ShowRecommendation(parent, Label(record), view, response =>
                    {
                        if (languageOffers.TryGetValue((id, instance), out var active) && ReferenceEquals(active.Done, done)) RespondSetup(response);
                    });
                    languageOffers[(id, instance)] = (close, done);
                    _ = ExpireOfferAsync(id, instance, done);
                }
                else RespondSetup(AgentLanguage.Show(parent, Label(record), view));
                break;
            case "review_finished":
                if (interviews.TryGetValue((id, instance), out var activeReview) && activeReview.Token == (long?)data["token"])
                    CloseInterview(id, instance);
                break;
            case "question":
            case "plan_review":
                ShowInterview(record, instance, data);
                break;
            case "approve":
                AgentStatus(record, instance, "waiting");
                var reply = new JsonObject { ["token"] = (long?)data["token"], ["approved"] = !Quitting && Writable && ConfirmAgentTool(record, data) };
                if (Quitting || HostSessions.GetValueOrDefault(id)?.Instance != instance || StatusOf(id) != "waiting") return;
                AgentStatus(record, instance, "busy");
                _ = ControlAgentAsync(id, "answer", reply);
                break;
            case "admitted":
                agentDelivery.OnAdmitted(id, instance);
                break;
            case "mcp_prepared":
            case "mcp_resource":
            case "resource_result":
                HandleAgentResourceEvent(id, instance, data);
                break;
            case "done":
                agentDelivery.OnDone(id, instance, data);
                FinishAgentTurn(id, instance);
                CloseInterview(id, instance);
                taskWaits.Remove(id);
                var doneError = (string?)data["error"];
                HandleAgentDonePreview(id, instance, data);
                AgentStatus(record, instance, "idle");
                CompletePendingAgentTurn(id, instance, doneError);
                if (languageOffers.Remove((id, instance), out var finished)) { finished.Close(); finished.Done.TrySetResult(); }
                Notify(id, "done");
                break;
        }
    }

    bool ConfirmAgentTool(SessionRecord record, JsonObject data)
    {
        if (windows.Values.FirstOrDefault(w => w.IsVisible) is not { } owner) return false;
        if ((string?)data["name"] is "ExitPlanMode" or "EnterPlanMode") return false;
        var background = (string?)data["name"] is "Bash" or "PowerShell" or "Exec"
            && data["input"] is JsonObject input && input["run_in_background"] is JsonValue flag && flag.TryGetValue<bool>(out var requested) && requested;
        var title = (string?)data["name"] switch
        {
            "WebSearch" => "Send this query to the listed search providers? Charges may apply.",
            "WebFetch" => "Fetch this URL and share content with the current model for extraction?",
            "Monitor" => "Run background Bash for up to 30 minutes and share stdout with the model?",
            "TaskStop" => "Stop this background command and its descendants?",
            "TaskOutput" => "Share background output with the model?",
            _ => background ? "Allow background command once?" : "Allow agent action once?",
        };
        var dialog = new Window { Owner = owner, Title = title, Width = 680, Height = 460, WindowStartupLocation = WindowStartupLocation.CenterOwner };
        var panel = new DockPanel { Margin = new Thickness(16) };
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Right };
        var deny = new Button { Content = "Deny", IsCancel = true, IsDefault = true, Padding = new Thickness(12, 6, 12, 6) };
        var allow = new Button { Content = "Allow once", Padding = deny.Padding, Margin = new Thickness(12, 0, 0, 0) };
        allow.Click += (_, _) => dialog.DialogResult = true;
        buttons.Children.Add(deny); buttons.Children.Add(allow); DockPanel.SetDock(buttons, Dock.Bottom); panel.Children.Add(buttons);
        var detail = data["input"]?.ToJsonString();
        panel.Children.Add(new TextBox { IsReadOnly = true, TextWrapping = TextWrapping.Wrap, VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Text = $"{Label(record)}\n{record.Cwd}\nTool: {data["name"]}\n\n{detail}" });
        dialog.Content = panel;
        return dialog.ShowDialog() == true;
    }
}
