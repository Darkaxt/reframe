using System.Text.Json.Nodes;
using System.Windows;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    readonly Dictionary<string, long> workspaceHistoryCommands = [];
    long nextWorkspaceHistoryCommand;

    async Task<bool> HandleAgentHistoryCommandAsync(SessionRecord record, int instance, string text)
    {
        var (cmd, args) = AgentWorktreeCommands.SplitCommand(text);
        var connection = Connection;
        var conversation = record.ClaudeSessionId;
        var cwd = record.Cwd;
        var generation = workspaceHistoryCommands[record.Id] = ++nextWorkspaceHistoryCommand;
        bool Current() => workspaceHistoryCommands.GetValueOrDefault(record.Id) == generation && Writable && !Quitting && connection is { IsOpen: true, IsObserver: false }
            && ReferenceEquals(Connection, connection) && ReferenceEquals(State.Sessions.GetValueOrDefault(record.Id), record)
            && HostSessions.GetValueOrDefault(record.Id)?.Instance == instance && record.ClaudeSessionId == conversation && record.Cwd == cwd;
        if (!Current()) return true;
        if (cmd is "/branch" or "/fork")
        {
            var branch = AgentBranchArguments.Parse(args);
            var error = branch is null ? "Usage: /branch [name] or /branch <message UUID> [--before]"
                : await SwitchAgentBranchAsync(record, instance, branch.At, branch.Before, branch.Name);
            if (Current() && error is not null) agentPreviews[record.Id] = cmd + ": " + error;
            return true;
        }
        var selection = AgentHistoryArguments.Parse(cmd, args);
        if (selection is null)
        {
            agentPreviews[record.Id] = $"{cmd}: Unclosed quote.";
            return true;
        }
        if (cmd == "/report" || selection.LegacyList)
        {
            var commandArgs = AgentWorktreeCommands.BuildHistoryCommandArgs(cmd, args);
            if (commandArgs is null) { agentPreviews[record.Id] = "Usage: /report <session-uuid>"; return true; }
            var (result, error) = await RequestAgentHistoryAsync(record, instance, new JsonObject { ["action"] = "command", ["args"] = commandArgs });
            if (Current()) agentPreviews[record.Id] = error is not null ? $"{cmd}: {error}" : (string?)result?["text"] ?? "No result.";
            return true;
        }
        if (cmd is not ("/sessions" or "/replay" or "/resume")) return false;
        if (windows.Values.FirstOrDefault(w => w.IsVisible) is not { } owner)
        {
            agentPreviews[record.Id] = "Open the session window to select history.";
            return true;
        }
        var callbacks = HistoryCallbacks(record, instance, Current);
        var query = selection.Query;
        var scope = selection.Scope;
        string? exact = cmd != "/sessions" && query.Length > 0 ? query : null;
        var targetCwd = selection.TargetCwd;
        if (exact is not null)
        {
            var (matches, error) = await callbacks.ListAsync(scope, exact, null, false, 0, 2);
            if (!Current()) return true;
            if (error is null && matches.Count == 1)
            {
                var selected = matches[0];
                if (cmd == "/replay") callbacks.Replay(selected.Id, scope, owner, Current);
                else await ResumeHistoryMatchAsync(record, callbacks, selected, scope, targetCwd);
                return true;
            }
        }
        AgentHistoryDialog.Show(owner, Label(record), conversation ?? "", callbacks, cmd, exact,
            cmd == "/sessions" ? query : null, scope, selection.Archived);
        return true;
    }

    async Task ResumeHistoryMatchAsync(SessionRecord record, AgentHistoryDialog.Callbacks callbacks, AgentHistorySession selected, string scope, string? targetCwd)
    {
        var (plan, error) = await callbacks.HandoffAsync(selected.Id, scope);
        if (!callbacks.IsCurrent()) return;
        if (error is not null || plan is null || plan.SessionId != selected.Id)
            agentPreviews[record.Id] = "/resume: " + (error ?? "No matching handoff plan returned.");
        else if (!plan.IsInPlace)
            agentPreviews[record.Id] = plan.FormatInertHandoff();
        else
        {
            var failure = await callbacks.ResumeAsync(selected.Id, targetCwd ?? plan.RecordedCwd ?? selected.RecordedCwd);
            if (failure is not null && callbacks.IsCurrent()) agentPreviews[record.Id] = "/resume failed: " + failure;
        }
    }

    AgentHistoryDialog.Callbacks HistoryCallbacks(SessionRecord record, int instance, Func<bool> current)
    {
        Task<(JsonObject? Result, string? Error)> Send(JsonObject request) => current()
            ? RequestAgentHistoryAsync(record, instance, request)
            : Task.FromResult<(JsonObject?, string?)>((null, "Session changed or disconnected"));
        static JsonObject Target(string action, string id, string scope) =>
            new() { ["action"] = action, ["conversation"] = id, ["scope"] = scope };
        return new(
            IsCurrent: current,
            ListAsync: async (scope, exact, filter, archived, offset, limit) =>
            {
                var action = archived ? "archived" : exact is not null ? "select" : "list";
                var request = new JsonObject { ["action"] = action, ["scope"] = scope, ["offset"] = offset, ["limit"] = limit };
                if (exact is not null) request["query"] = exact;
                if (!string.IsNullOrWhiteSpace(filter)) request[exact is null ? "query" : "filterQuery"] = filter;
                var (result, error) = await Send(request);
                if (error is not null || result?["sessions"] is not JsonArray sessions)
                    return ([], error ?? "Invalid history list response");
                return (sessions.Select(AgentHistorySession.FromJson).OfType<AgentHistorySession>().ToList(), null);
            },
            Replay: (id, scope, owner, valid) => AgentReplayDialog.Show(owner, id, valid, (view, revision, cursor, step) =>
            {
                var request = Target("replay", id, scope);
                request["view"] = view;
                if (revision is not null) request["revision"] = revision;
                if (cursor is not null) request["cursor"] = cursor;
                if (step is int number) request["step"] = number;
                return Send(request);
            }),
            ReportAsync: async (id, scope, format) =>
            {
                var request = Target("report", id, scope);
                request["format"] = format;
                var (result, error) = await Send(request);
                return ((string?)result?["text"], error);
            },
            HandoffAsync: async (id, scope) =>
            {
                var (result, error) = await Send(Target("handoff", id, scope));
                return (AgentHandoffPlan.FromJson(result), error);
            },
            MessagesAsync: async (offset, limit) =>
            {
                var (result, error) = await Send(new JsonObject { ["action"] = "messages", ["offset"] = offset, ["limit"] = limit });
                return (result is null ? null : AgentMessagesPage.FromJson(result), error);
            },
            ResumeAsync: (id, cwd) => current() ? SwitchAgentResumeAsync(record, instance, id, cwd) : Task.FromResult<string?>("Session changed"),
            BranchAsync: (at, before, name) => current() ? SwitchAgentBranchAsync(record, instance, at, before, name) : Task.FromResult<string?>("Session changed"),
            ArchiveAsync: async (row, scope, restore) =>
            {
                var action = restore ? "restore" : "archive";
                if (row.SelectionToken is not { Length: > 0 } token) return "Missing selection token";
                var request = Target(action, row.Id, scope);
                request["selectionToken"] = token;
                request["confirmed"] = true;
                var (result, error) = await Send(request);
                if (error is not null) return error;
                return (string?)result?["kind"] == action && (string?)result?["conversation"] == row.Id
                    && (bool?)result?["archived"] == !restore ? null : "Host did not confirm the requested archive state";
            });
    }
}
