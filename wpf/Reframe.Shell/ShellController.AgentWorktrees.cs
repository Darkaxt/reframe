// Foreground worktree status, interactive exit preview/confirmation, /ide open,
// sibling history selector and transactional /resume + /branch switching (#402 T10/T11/T16-T19).
using System.IO;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    readonly Dictionary<string, AgentWorktreeStatus> agentWorktrees = [];
    readonly Dictionary<string, long> agentWorktreeStatusSeq = [];
    readonly Dictionary<(string Id, int Instance, ulong RequestId), TaskCompletionSource<(JsonObject? Result, string? Error)>> pendingExitPreviews = [];
    readonly Dictionary<(string Id, int Instance, ulong RequestId), TaskCompletionSource<(JsonObject? Result, string? Error)>> pendingHistoryRequests = [];
    readonly Dictionary<(string Id, int Instance), (AgentSubmission Submission, TaskCompletionSource<(string? Error, long StatusSeq, AgentWorktreeStatus? Status)> Done)> pendingTurnCompletions = [];
    readonly HashSet<string> exitInProgress = [];
    long nextWorktreeRequestId;
    long nextWorktreeStatusSeq;

    public AgentWorktreeStatus? AgentWorktreeOf(string sessionId) => agentWorktrees.GetValueOrDefault(sessionId);
    long AgentWorktreeStatusSeq(string sessionId) => agentWorktreeStatusSeq.GetValueOrDefault(sessionId);

    public string AgentEffectiveCwd(string sessionId)
    {
        var fallback = State.Sessions.GetValueOrDefault(sessionId)?.Cwd ?? "";
        return agentWorktrees.TryGetValue(sessionId, out var wt) ? wt.EffectiveCwd(fallback) : fallback;
    }

    void UpdateAgentWorktree(string id, JsonNode? worktreeNode)
    {
        var parsed = AgentWorktreeStatus.FromJson(worktreeNode);
        if (parsed is null) agentWorktrees.Remove(id);
        else agentWorktrees[id] = parsed;
        agentWorktreeStatusSeq[id] = Interlocked.Increment(ref nextWorktreeStatusSeq);
        foreach (var window in windows.Values) window.HostStatusChanged(id);
    }

    void ClearAgentWorktreeState(string id, int? instance = null)
    {
        agentWorktrees.Remove(id);
        agentWorktreeStatusSeq.Remove(id);
        exitInProgress.Remove(id);
        foreach (var key in pendingExitPreviews.Keys.Where(k => k.Id == id && (instance is null || k.Instance == instance)).ToList())
            if (pendingExitPreviews.Remove(key, out var tcs)) tcs.TrySetResult((null, "Session closed or disconnected"));
        foreach (var key in pendingHistoryRequests.Keys.Where(k => k.Id == id && (instance is null || k.Instance == instance)).ToList())
            if (pendingHistoryRequests.Remove(key, out var tcs)) tcs.TrySetResult((null, "Session closed or disconnected"));
        foreach (var key in pendingTurnCompletions.Keys.Where(k => k.Id == id && (instance is null || k.Instance == instance)).ToList())
            if (pendingTurnCompletions.Remove(key, out var waiter)) waiter.Done.TrySetResult(("Session closed or disconnected", 0, null));
    }

    void CompleteExitPreviewEvent(string id, int instance, JsonObject data)
    {
        if ((ulong?)data["requestId"] is not { } reqId) return;
        if (pendingExitPreviews.Remove((id, instance, reqId), out var tcs))
            tcs.TrySetResult((data["result"] as JsonObject, (string?)data["error"]));
    }

    void CompleteHistoryEvent(string id, int instance, JsonObject data)
    {
        if ((ulong?)data["requestId"] is not { } reqId) return;
        if (pendingHistoryRequests.Remove((id, instance, reqId), out var tcs))
            tcs.TrySetResult((data["result"] as JsonObject, (string?)data["error"]));
    }

    void CompletePendingAgentTurn(string id, int instance, string? error)
    {
        if (pendingTurnCompletions.Remove((id, instance), out var waiter))
            waiter.Done.TrySetResult((error, AgentWorktreeStatusSeq(id), AgentWorktreeOf(id)));
    }

    void HandleAgentSwitchedEvent(SessionRecord record, int instance, JsonObject data)
    {
        var nextConversation = (string?)data["conversation"];
        var nextLaunchRoot = (string?)data["launchRoot"];
        if (string.IsNullOrWhiteSpace(nextConversation) || string.IsNullOrWhiteSpace(nextLaunchRoot)) return;
        if (HostSessions.GetValueOrDefault(record.Id)?.Instance != instance) return;

        ReleasePreparedWait(record.Id, instance);
        ClearAgentResourceState(record.Id, instance);
        foreach (var key in pendingExitPreviews.Keys.Where(k => k.Id == record.Id && k.Instance == instance).ToArray())
            if (pendingExitPreviews.Remove(key, out var preview)) preview.TrySetResult((null, "Conversation changed"));
        foreach (var key in pendingHistoryRequests.Keys.Where(k => k.Id == record.Id && k.Instance == instance).ToArray())
            if (pendingHistoryRequests.Remove(key, out var history)) history.TrySetResult((null, "Conversation changed"));
        record.ClaudeSessionId = nextConversation;
        record.Cwd = nextLaunchRoot;
        if (HostSessions.TryGetValue(record.Id, out var host))
            HostSessions[record.Id] = host with { ClaudeSessionId = nextConversation };
        Save();

        if (data["status"] is JsonObject status) AgentMetrics(record.Id, status);
        HeaderChanged(record.Id);
        foreach (var window in windows.Values) window.HostStatusChanged(record.Id);
    }

    /// <summary>Foreground session end entry point (tile close, keyboard close, /exit, /quit).
    /// Runs off-router exit preview when an active worktree is present; never disposes on cancel, stale or failure.</summary>
    public async Task RequestEndSessionAsync(string windowId, string sessionId, bool closeIfEmpty = true)
    {
        if (!Writable || Quitting || !State.Sessions.TryGetValue(sessionId, out var record)) return;
        if (!record.Launch.UseRustAgent || !HostSessions.TryGetValue(sessionId, out var host)
            || AgentWorktreeOf(sessionId) is not { IsActive: true })
        {
            EndSession(windowId, sessionId, closeIfEmpty);
            return;
        }
        if (!exitInProgress.Add(sessionId)) return;
        try
        {
            var connection = Connection;
            if (connection is not { IsOpen: true, IsObserver: false }
                || windows.Values.FirstOrDefault(w => w.IsVisible) is not { } owner)
            {
                // Lost connection or no interactive channel: preserve for recovery.
                EndSession(windowId, sessionId, closeIfEmpty);
                return;
            }
            var conversation = record.ClaudeSessionId;
            var previewStatusSeq = AgentWorktreeStatusSeq(sessionId);
            bool CurrentExit() => !Quitting && ReferenceEquals(connection, Connection)
                && HostSessions.GetValueOrDefault(sessionId)?.Instance == host.Instance
                && record.ClaudeSessionId == conversation && StatusOf(sessionId) == "idle"
                && AgentWorktreeStatusSeq(sessionId) == previewStatusSeq;
            agentPreviews[sessionId] = "Inspecting worktree before exit…";
            var (preview, previewError) = await RequestExitPreviewAsync(record, host.Instance, connection);
            if (!CurrentExit()) return;
            if (previewError is not null || preview is null)
            {
                agentPreviews[sessionId] = "Exit preview failed; staying in session. Inspect worktree state before retrying: " + (previewError ?? "no preview returned");
                return;
            }
            if (!preview.Active)
            {
                EndSession(windowId, sessionId, closeIfEmpty);
                return;
            }

            var choice = AgentWorktreeExitDialog.Show(owner, Label(record), preview);
            if (choice == AgentWorktreeExitChoice.Cancel)
            {
                agentPreviews.Remove(sessionId);
                return;
            }
            if (!CurrentExit()) return;

            var command = choice == AgentWorktreeExitChoice.Remove ? preview.RemoveCommand() : "/worktree keep";
            var statusSeqBefore = AgentWorktreeStatusSeq(sessionId);
            var turnSubmission = new AgentSubmission();
            var turnDone = new TaskCompletionSource<(string? Error, long StatusSeq, AgentWorktreeStatus? Status)>(TaskCreationOptions.RunContinuationsAsynchronously);
            var turnKey = (sessionId, host.Instance);
            pendingTurnCompletions[turnKey] = (turnSubmission, turnDone);
            var submitted = await SubmitAgentAsync(record, command, localCommand: true, interactive: true, submission: turnSubmission);
            if (!submitted)
            {
                if (pendingTurnCompletions.TryGetValue(turnKey, out var active) && ReferenceEquals(active.Submission, turnSubmission))
                    pendingTurnCompletions.Remove(turnKey);
                agentPreviews[sessionId] = "Could not start worktree exit command; staying in session. Inspect worktree state before retrying.";
                return;
            }

            var (turnError, statusSeqAtDone, statusAtDone) = await turnDone.Task;
            if (Quitting || !ReferenceEquals(connection, Connection) || HostSessions.GetValueOrDefault(sessionId)?.Instance != host.Instance)
                return;

            if (AgentWorktreeCommands.CanFinishAfterExitTurn(submitted, turnError, statusSeqBefore, statusSeqAtDone, statusAtDone))
                EndSession(windowId, sessionId, closeIfEmpty);
            else
                agentPreviews[sessionId] = "Worktree exit did not confirm a cleared state; inspect worktree and branch state before retrying: "
                    + (turnError ?? (statusAtDone is null ? "no fresh status reply" : $"state is '{statusAtDone.State}'"));
        }
        finally
        {
            exitInProgress.Remove(sessionId);
        }
    }

    async Task<(AgentWorktreeExitPreview? Preview, string? Error)> RequestExitPreviewAsync(SessionRecord record, int instance, HostConnection connection)
    {
        var reqId = (ulong)Interlocked.Increment(ref nextWorktreeRequestId);
        var key = (record.Id, instance, reqId);
        var tcs = new TaskCompletionSource<(JsonObject? Result, string? Error)>(TaskCreationOptions.RunContinuationsAsynchronously);
        pendingExitPreviews[key] = tcs;

        var request = AgentRequest(record, instance);
        request["interactive"] = true;
        request["requestId"] = reqId;
        try
        {
            await connection.CallAsync("agent", "exitPreview", request);
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            pendingExitPreviews.Remove(key);
            return (null, e.Message);
        }
        try
        {
            var (result, error) = await tcs.Task.WaitAsync(TimeSpan.FromSeconds(30));
            return (AgentWorktreeExitPreview.FromJson(result), error);
        }
        catch (TimeoutException)
        {
            pendingExitPreviews.Remove(key);
            return (null, "Timed out waiting for exit preview");
        }
    }

    async Task<(JsonObject? Result, string? Error)> RequestAgentHistoryAsync(SessionRecord record, int instance, JsonObject payload)
    {
        if (Connection is not { IsOpen: true, IsObserver: false } connection)
            return (null, "No writable agent host");
        var reqId = (ulong)Interlocked.Increment(ref nextWorktreeRequestId);
        var key = (record.Id, instance, reqId);
        var tcs = new TaskCompletionSource<(JsonObject? Result, string? Error)>(TaskCreationOptions.RunContinuationsAsynchronously);
        pendingHistoryRequests[key] = tcs;

        payload["sessionId"] = record.Id;
        payload["instance"] = instance;
        payload["profile"] = App.ProfileDir;
        payload["cwd"] = record.Cwd;
        payload["interactive"] = true;
        payload["requestId"] = reqId;
        try
        {
            await connection.CallAsync("agent", "history", payload);
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            pendingHistoryRequests.Remove(key);
            return (null, e.Message);
        }
        try
        {
            return await tcs.Task.WaitAsync(TimeSpan.FromSeconds(30));
        }
        catch (TimeoutException)
        {
            pendingHistoryRequests.Remove(key);
            return (null, "Timed out waiting for history result");
        }
    }

    async Task<(string? EditorRoot, string? Error)> RequestEditorRootAsync(SessionRecord record, int instance, HostConnection connection)
    {
        var reqId = (ulong)Interlocked.Increment(ref nextWorktreeRequestId);
        var key = (record.Id, instance, reqId);
        var tcs = new TaskCompletionSource<(JsonObject? Result, string? Error)>(TaskCreationOptions.RunContinuationsAsynchronously);
        pendingExitPreviews[key] = tcs;

        var request = AgentRequest(record, instance);
        request["interactive"] = true;
        request["editorOnly"] = true;
        request["requestId"] = reqId;
        try
        {
            await connection.CallAsync("agent", "exitPreview", request);
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            pendingExitPreviews.Remove(key);
            return (null, e.Message);
        }
        try
        {
            var (result, error) = await tcs.Task.WaitAsync(TimeSpan.FromSeconds(30));
            return ((string?)result?["editorRoot"], error);
        }
        catch (TimeoutException)
        {
            pendingExitPreviews.Remove(key);
            return (null, "Timed out validating checkout root");
        }
    }

    async Task<bool> OpenAgentIdeAsync(SessionRecord record, int instance)
    {
        var id = record.Id;
        if (Quitting || !Writable || Connection is not { IsOpen: true, IsObserver: false } connection
            || HostSessions.GetValueOrDefault(id)?.Instance != instance)
        {
            agentPreviews[id] = "/ide open refused: session is not connected or instance is stale.";
            return true;
        }
        if (StatusOf(id) != "idle")
        {
            agentPreviews[id] = "/ide open refused: wait for the active turn to finish.";
            return true;
        }
        agentPreviews[id] = "Validating checkout root for editor…";
        var (initialRoot, initialError) = await RequestEditorRootAsync(record, instance, connection);
        if (Quitting || !ReferenceEquals(connection, Connection) || HostSessions.GetValueOrDefault(id)?.Instance != instance)
            return false;
        if (initialError is not null || string.IsNullOrWhiteSpace(initialRoot))
        {
            agentPreviews[id] = "/ide open failed: " + (initialError ?? "no verified checkout root returned");
            return true;
        }
        var owner = windows.Values.FirstOrDefault(w => w.IsVisible);
        var (selected, pickMessage) = AgentIdeDialog.PickEditor(owner, Label(record), initialRoot);
        if (selected is null)
        {
            agentPreviews[id] = pickMessage ?? "Editor launch cancelled.";
            return true;
        }
        if (Quitting || !ReferenceEquals(connection, Connection) || HostSessions.GetValueOrDefault(id)?.Instance != instance || StatusOf(id) != "idle")
        {
            agentPreviews[id] = "/ide open refused: session state changed during editor selection.";
            return true;
        }
        var (revalidatedRoot, revalError) = await RequestEditorRootAsync(record, instance, connection);
        if (Quitting || !ReferenceEquals(connection, Connection) || HostSessions.GetValueOrDefault(id)?.Instance != instance || StatusOf(id) != "idle")
            return false;
        if (AgentIdeDiscovery.ValidateEditorRootRevalidation(initialRoot, revalidatedRoot, revalError) is { } mismatch)
        {
            agentPreviews[id] = "/ide open refused: " + mismatch;
            return true;
        }
        agentPreviews[id] = AgentIdeDialog.LaunchEditor(selected, revalidatedRoot!);
        return true;
    }

    async Task<bool> HandleAgentHistoryCommandAsync(SessionRecord record, int instance, string text)
    {
        var (cmd, args) = AgentWorktreeCommands.SplitCommand(text);
        if (cmd == "/sessions" && string.IsNullOrWhiteSpace(args))
        {
            OpenAgentHistoryDialog(record, instance);
            return true;
        }
        if (cmd is "/sessions" or "/replay" or "/report")
        {
            var commandArgs = AgentWorktreeCommands.BuildHistoryCommandArgs(cmd, args);
            if (commandArgs is null)
            {
                agentPreviews[record.Id] = $"Usage: {cmd} <session-uuid>";
                return true;
            }
            var (result, error) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "command", ["args"] = commandArgs });
            agentPreviews[record.Id] = error is not null ? $"{cmd}: {error}" : (string?)result?["text"] ?? "No result.";
            return true;
        }
        if (cmd == "/resume")
        {
            var parts = args.Split(' ', 2, StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            if (parts.Length == 0) { agentPreviews[record.Id] = "Usage: /resume <session-uuid> [target-cwd]"; return true; }
            var (handoffJson, handoffErr) = await RequestAgentHistoryAsync(record, instance, new JsonObject
            {
                ["action"] = "handoff", ["conversation"] = parts[0], ["scope"] = "siblings",
            });
            if (handoffErr is not null) { agentPreviews[record.Id] = "/resume: " + handoffErr; return true; }
            var plan = AgentHandoffPlan.FromJson(handoffJson);
            if (plan is { IsInPlace: false })
            {
                agentPreviews[record.Id] = plan.FormatInertHandoff();
                return true;
            }
            var targetCwd = parts.Length > 1 ? parts[1] : plan?.RecordedCwd ?? record.Cwd;
            var err = await SwitchAgentResumeAsync(record, instance, parts[0], targetCwd);
            if (err is not null) agentPreviews[record.Id] = "/resume failed: " + err;
            return true;
        }
        if (cmd == "/branch")
        {
            var parts = args.Split(' ', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
            if (parts.Length == 0) { agentPreviews[record.Id] = "Usage: /branch <message-uuid> [--before]"; return true; }
            var before = parts.Any(p => p == "--before");
            var err = await SwitchAgentBranchAsync(record, instance, parts[0], before);
            if (err is not null) agentPreviews[record.Id] = "/branch failed: " + err;
            return true;
        }
        return false;
    }

    void OpenAgentHistoryDialog(SessionRecord record, int instance)
    {
        if (windows.Values.FirstOrDefault(w => w.IsVisible) is not { } owner) return;
        var callbacks = new AgentHistoryDialog.Callbacks(
            ListAsync: async (scope, query, offset, limit) =>
            {
                var req = new JsonObject { ["action"] = "list", ["scope"] = scope, ["offset"] = offset, ["limit"] = limit };
                if (!string.IsNullOrWhiteSpace(query)) req["query"] = query;
                var (res, err) = await RequestAgentHistoryAsync(record, instance, req);
                if (err is not null) return ([], err);
                var list = (res?["sessions"] as JsonArray)?.Select(AgentHistorySession.FromJson).OfType<AgentHistorySession>().ToList() ?? [];
                return (list, null);
            },
            ReplayAsync: async (convId, scope) =>
            {
                var (res, err) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "replay", ["conversation"] = convId, ["scope"] = scope });
                if (err is not null) return (null, err);
                return (AgentReplayMessage.FormatFullReplay(convId, res?["messages"]), null);
            },
            ReportAsync: async (convId, scope, format) =>
            {
                var (res, err) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "report", ["conversation"] = convId, ["scope"] = scope, ["format"] = format });
                return ((string?)res?["text"], err);
            },
            HandoffAsync: async (convId, scope) =>
            {
                var (res, err) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "handoff", ["conversation"] = convId, ["scope"] = scope });
                return (AgentHandoffPlan.FromJson(res), err);
            },
            MessagesAsync: async (offset, limit) =>
            {
                var (res, err) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "messages", ["offset"] = offset, ["limit"] = limit });
                if (err is not null) return (null, err);
                return (AgentMessagesPage.FromJson(res), null);
            },
            ResumeAsync: (convId, targetCwd) => SwitchAgentResumeAsync(record, instance, convId, targetCwd),
            BranchAsync: (atUuid, before) => SwitchAgentBranchAsync(record, instance, atUuid, before));
        AgentHistoryDialog.Show(owner, Label(record), record.ClaudeSessionId, callbacks);
    }

    async Task<string?> SwitchAgentResumeAsync(SessionRecord record, int instance, string targetConversation, string targetCwd)
    {
        if (Connection is not { IsOpen: true, IsObserver: false } connection) return "No writable agent host";
        var request = AgentRequest(record, instance);
        request["conversation"] = targetConversation;
        request["targetCwd"] = targetCwd;
        request["interactive"] = true;
        return await DispatchAgentSwitchAsync(record, instance, connection, "resume", request);
    }

    async Task<string?> SwitchAgentBranchAsync(SessionRecord record, int instance, string atMessageUuid, bool before)
    {
        if (Connection is not { IsOpen: true, IsObserver: false } connection) return "No writable agent host";
        var request = AgentRequest(record, instance);
        request["destination"] = Guid.NewGuid().ToString();
        request["at"] = atMessageUuid;
        request["before"] = before;
        request["interactive"] = true;
        return await DispatchAgentSwitchAsync(record, instance, connection, "branch", request);
    }

    async Task<string?> DispatchAgentSwitchAsync(SessionRecord record, int instance, HostConnection connection, string method, JsonObject request)
    {
        if (!ReferenceEquals(Connection, connection) || HostSessions.GetValueOrDefault(record.Id)?.Instance != instance
            || StatusOf(record.Id) != "idle" || exitInProgress.Contains(record.Id)
            || pendingTurnCompletions.ContainsKey((record.Id, instance)))
            return "The session is no longer idle or current.";
        var turnSubmission = new AgentSubmission();
        var turnDone = new TaskCompletionSource<(string? Error, long StatusSeq, AgentWorktreeStatus? Status)>(TaskCreationOptions.RunContinuationsAsynchronously);
        var turnKey = (record.Id, instance);
        pendingTurnCompletions[turnKey] = (turnSubmission, turnDone);
        var turn = BeginAgentTurn(record.Id, instance, turnSubmission);
        AgentStatus(record, instance, "busy");
        try
        {
            await connection.CallAsync("agent", method, request);
        }
        catch (Exception e) when (e is IOException or HostServiceException)
        {
            if (pendingTurnCompletions.TryGetValue(turnKey, out var active) && ReferenceEquals(active.Submission, turnSubmission))
                pendingTurnCompletions.Remove(turnKey);
            if (ReferenceEquals(agentTurns.GetValueOrDefault((record.Id, instance)), turn))
            {
                FinishAgentTurn(record.Id, instance);
                AgentStatus(record, instance, "idle");
            }
            return e.Message;
        }
        var (error, _, _) = await turnDone.Task;
        return error;
    }
}
