using System.IO;
using System.Text;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

[assembly: System.Runtime.CompilerServices.InternalsVisibleTo("Reframe.Shell.Tests")]

namespace Reframe.Shell;

internal enum AgentSubmitOutcome
{
    Failed,
    Accepted,
    PreparedWaiting,
}

public sealed record AgentResourceSuggestion(
    string Kind,
    string Server,
    string Uri,
    string Insert,
    string Label,
    string Description,
    double Score);

public sealed record AgentResourceSuggestionsResult(
    string State,
    IReadOnlyList<AgentResourceSuggestion> Items,
    string? Text,
    int? Resources,
    int? Servers,
    int? NotOffered,
    IReadOnlyList<string> FailedServers,
    int Instance = 0,
    long ListGeneration = 0);

sealed partial class ShellController
{
    public const int MaxResourceSuggestionQueryBytes = 1024;
    const int MaxResourcePreviewChars = 4096;

    readonly Dictionary<(string Id, int Instance), bool> agentPreparedWaiting = [];
    readonly Dictionary<string, long> agentResourceGenerations = [];
    readonly Dictionary<string, string> resourcePreparedNotices = [];
    readonly Dictionary<string, string> resourceAttachmentNotices = [];
    readonly Dictionary<string, string> resourceResultNotices = [];

    public string AgentResourceSnapshot(string sessionId)
    {
        var inst = HostSessions.TryGetValue(sessionId, out var host) ? host.Instance : 0;
        var gen = agentResourceGenerations.GetValueOrDefault(sessionId);
        return $"{inst}|{gen}";
    }

    long BumpResourceGeneration(string sessionId) =>
        agentResourceGenerations[sessionId] = agentResourceGenerations.GetValueOrDefault(sessionId) + 1;

    internal bool IsAgentPreparedWaiting(string sessionId) =>
        HostSessions.TryGetValue(sessionId, out var host)
        && agentPreparedWaiting.ContainsKey((sessionId, host.Instance));

    internal void MarkAgentPreparedWaiting(string sessionId, int instance)
    {
        if (HostSessions.GetValueOrDefault(sessionId)?.Instance != instance) return;
        agentPreparedWaiting[(sessionId, instance)] = true;
    }

    internal void ClearAgentTurnResourceNotices(string sessionId)
    {
        resourceAttachmentNotices.Remove(sessionId);
        resourceResultNotices.Remove(sessionId);
    }

    internal void ClearAgentResourceState(string sessionId, int? instance = null)
    {
        BumpResourceGeneration(sessionId);
        if (instance is { } inst)
            agentPreparedWaiting.Remove((sessionId, inst));
        else
            foreach (var key in agentPreparedWaiting.Keys.Where(k => k.Id == sessionId).ToArray())
                agentPreparedWaiting.Remove(key);
        resourcePreparedNotices.Remove(sessionId);
        resourceAttachmentNotices.Remove(sessionId);
        resourceResultNotices.Remove(sessionId);
    }

    void ReleasePreparedWait(string sessionId, int instance)
    {
        var hadWait = agentPreparedWaiting.Remove((sessionId, instance));
        if (!hadWait) return;
        typedInto.Remove(sessionId);
        // Retry any queued unattended runs immediately on the host release signal, not on a guessed timer.
        if (!Quitting) _ = System.Windows.Application.Current?.Dispatcher.InvokeAsync(TickTasks);
    }

    internal string FormatAgentResourcePreview(string sessionId)
    {
        var parts = new List<string>(3);
        if (resourcePreparedNotices.TryGetValue(sessionId, out var prepared) && !string.IsNullOrWhiteSpace(prepared))
            parts.Add(prepared);
        if (resourceAttachmentNotices.TryGetValue(sessionId, out var attached) && !string.IsNullOrWhiteSpace(attached))
            parts.Add(attached);
        if (resourceResultNotices.TryGetValue(sessionId, out var result) && !string.IsNullOrWhiteSpace(result))
            parts.Add(result);
        return string.Join("\n", parts);
    }

    public async Task<AgentResourceSuggestionsResult?> AgentResourceSuggestionsAsync(string sessionId, string query, CancellationToken cancellationToken = default)
    {
        if (Quitting || cancellationToken.IsCancellationRequested) return null;
        if (Encoding.UTF8.GetByteCount(query) > MaxResourceSuggestionQueryBytes) return null;
        // Typing before prepare must never bootstrap or open an agent session.
        if (Connection is not { IsOpen: true, IsObserver: false } connection
            || !HostSessions.TryGetValue(sessionId, out var host)
            || !State.Sessions.TryGetValue(sessionId, out var record)
            || !record.Launch.UseRustAgent)
            return null;

        var request = new JsonObject
        {
            ["sessionId"] = record.Id,
            ["instance"] = host.Instance,
            ["conversation"] = record.ClaudeSessionId,
            ["cwd"] = record.Cwd,
            ["profile"] = App.ProfileDir,
            ["query"] = query,
        };
        try
        {
            var raw = await connection.CallAsync("agent", "resourceSuggestions", request);
            if (cancellationToken.IsCancellationRequested
                || !ReferenceEquals(connection, Connection)
                || !connection.IsOpen
                || HostSessions.GetValueOrDefault(sessionId)?.Instance != host.Instance)
                return null;
            if (raw is not JsonObject obj) return null;
            var gen = agentResourceGenerations.GetValueOrDefault(sessionId);
            var parsed = ParseResourceSuggestions(obj, host.Instance, gen);
            if (parsed.State == "none") ReleasePreparedWait(sessionId, host.Instance);
            return parsed;
        }
        catch (Exception e) when (e is IOException or HostServiceException or OperationCanceledException)
        {
            return null;
        }
    }

    public static AgentResourceSuggestionsResult ParseResourceSuggestions(JsonObject obj, int instance = 0, long listGeneration = 0)
    {
        var state = (string?)obj["state"] ?? "none";
        var text = (string?)obj["text"];
        var resources = (int?)obj["resources"];
        var servers = (int?)obj["servers"];
        var notOffered = (int?)obj["notOffered"];
        var failedServers = ReadStringArray(obj["failedServers"]);
        var items = new List<AgentResourceSuggestion>();
        if (obj["items"] is JsonArray arr)
        {
            foreach (var node in arr)
            {
                if (node is not JsonObject item) continue;
                var insert = (string?)item["insert"];
                if (string.IsNullOrEmpty(insert)) continue;
                items.Add(new AgentResourceSuggestion(
                    Kind: (string?)item["kind"] ?? "resource",
                    Server: (string?)item["server"] ?? "",
                    Uri: (string?)item["uri"] ?? "",
                    Insert: insert,
                    Label: (string?)item["label"] ?? insert,
                    Description: (string?)item["description"] ?? "",
                    Score: (double?)item["score"] ?? 0));
            }
        }
        return new AgentResourceSuggestionsResult(state, items, text, resources, servers, notOffered, failedServers, instance, listGeneration);
    }

    internal bool HandleAgentResourceEvent(string id, int instance, JsonObject data)
    {
        switch ((string?)data["kind"])
        {
            case "mcp_prepared":
                BumpResourceGeneration(id);
                var state = (string?)data["state"] ?? "none";
                if (state == "none")
                {
                    var text = FormatPreparedNotice(data);
                    if (string.IsNullOrWhiteSpace(text)) resourcePreparedNotices.Remove(id);
                    else resourcePreparedNotices[id] = text;
                    ReleasePreparedWait(id, instance);
                }
                else
                {
                    resourcePreparedNotices[id] = FormatPreparedNotice(data);
                }
                return true;

            case "mcp_resource":
                var attachText = FormatResourceAttachmentNotice(data);
                if (!string.IsNullOrWhiteSpace(attachText))
                    resourceAttachmentNotices[id] = AppendBoundedLine(resourceAttachmentNotices.GetValueOrDefault(id, ""), attachText);
                return true;

            case "resource_result":
                var resultText = FormatResourceResultNotice(data);
                if (!string.IsNullOrWhiteSpace(resultText))
                    resourceResultNotices[id] = AppendBoundedLine(resourceResultNotices.GetValueOrDefault(id, ""), resultText);
                return true;

            default:
                return false;
        }
    }

    internal void HandleAgentDonePrepared(string id, int instance, JsonObject data)
    {
        var prepared = (bool?)data["prepared"] == true;
        if (!prepared)
        {
            BumpResourceGeneration(id);
            resourcePreparedNotices.Remove(id);
            ReleasePreparedWait(id, instance);
        }
        // Keep attachment failures and resource results visible through idle; cleared on accepted next turn.
    }

    public static string FormatPreparedNotice(JsonObject data)
    {
        var state = (string?)data["state"] ?? "none";
        var text = (string?)data["text"];
        var resources = (int?)data["resources"];
        var servers = (int?)data["servers"];
        var notOffered = (int?)data["notOffered"];
        var failedServers = ReadStringArray(data["failedServers"]);

        if (state == "none")
            return string.IsNullOrWhiteSpace(text) ? "" : TrimBounded(text);

        var sb = new StringBuilder();
        sb.Append(state == "changed" ? "MCP resources updated" : "MCP resources prepared");
        if (servers is { } s && resources is { } r)
            sb.Append($" ({r} resources across {s} servers)");
        else if (resources is { } rOnly)
            sb.Append($" ({rOnly} resources)");
        if (failedServers.Count > 0)
            sb.Append($" · failed: {string.Join(", ", failedServers)}");
        if (notOffered is > 0)
            sb.Append($" · {notOffered} not offered");
        if (!string.IsNullOrWhiteSpace(text))
            sb.Append($" · {text.Trim()}");
        return TrimBounded(sb.ToString());
    }

    public static string FormatResourceAttachmentNotice(JsonObject data)
    {
        var state = (string?)data["state"] ?? "reading";
        var server = (string?)data["server"] ?? "";
        var uri = (string?)data["uri"] ?? "";
        var text = (string?)data["text"];
        var target = string.IsNullOrEmpty(server) ? uri : $"{server}:{uri}";
        var prefix = state switch
        {
            "attached" => $"Attached resource {target}",
            "failed" => $"Resource failed {target}",
            _ => $"Reading resource {target}…",
        };
        if (string.IsNullOrWhiteSpace(text)) return TrimBounded(prefix);
        return TrimBounded($"{prefix} — {text.Trim()}");
    }

    public static string FormatResourceResultNotice(JsonObject data)
    {
        var tool = (string?)data["tool"] ?? "resource";
        var isError = (bool?)data["is_error"] == true;
        var text = (string?)data["text"] ?? "";
        var header = isError ? $"{tool} (error)" : tool;
        if (string.IsNullOrWhiteSpace(text)) return header;
        var formatted = $"{header}: {text.Trim()}";
        if (formatted.Length > MaxResourcePreviewChars)
            return formatted[..MaxResourcePreviewChars] + "… [display shortened]";
        return formatted;
    }

    static IReadOnlyList<string> ReadStringArray(JsonNode? node)
    {
        if (node is not JsonArray arr) return [];
        var list = new List<string>(arr.Count);
        foreach (var item in arr)
            if ((string?)item is { Length: > 0 } value) list.Add(value);
        return list;
    }

    static string AppendBoundedLine(string existing, string line)
    {
        var combined = string.IsNullOrEmpty(existing) ? line : existing + "\n" + line;
        return combined.Length <= MaxResourcePreviewChars ? combined : combined[^MaxResourcePreviewChars..];
    }

    static string TrimBounded(string text) =>
        text.Length <= MaxResourcePreviewChars ? text : text[..MaxResourcePreviewChars] + "… [display shortened]";
}
