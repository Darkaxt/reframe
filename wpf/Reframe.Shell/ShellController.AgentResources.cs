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
    sealed class ResourceResultHistory
    {
        public List<string> Metas { get; } = [];
        public int OmittedPriorCount { get; set; }
        public string LatestBody { get; set; } = "";
    }

    const int MaxStoredResourceResultMetas = 64;

    /// <summary>All that is shown of one preparation. A newer one replaces it whole and every release drops it whole, so no
    /// part can outlive the preparation. <paramref name="Details"/> is the answer of the `/mcp prepare` turn or of the last
    /// `/mcp status` since, which repeats it with the state of the servers.</summary>
    sealed record PreparedNotice(int Instance, string Summary, string Details = "");

    const string PreparationReleased = "The MCP preparation was released before it could be used. /mcp prepare";

    readonly Dictionary<string, PreparedNotice> resourcePreparedNotices = [];
    // Threads whose running turn answers with the state of a preparation: it reported one, or it is /mcp status while one
    // is held. The answers of all other turns are ordinary local output.
    readonly HashSet<string> preparationTurns = [];
    readonly Dictionary<string, string> resourceAttachmentNotices = [];
    readonly Dictionary<string, string> resourceResultNotices = [];
    readonly Dictionary<string, ResourceResultHistory> resourceResultHistory = [];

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
        resourceResultHistory.Remove(sessionId);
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
        preparationTurns.Remove(sessionId);
        resourceAttachmentNotices.Remove(sessionId);
        resourceResultNotices.Remove(sessionId);
        resourceResultHistory.Remove(sessionId);
    }

    /// <summary>As the host's `/mcp` parser reads it.</summary>
    internal static bool IsResourceStatusCommand(string text) =>
        text.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries) is ["/mcp"] or ["/mcp", "status"];

    /// <summary>For each submitted turn, before anything can answer it. Between turns a notice means a held preparation.</summary>
    internal void BeginAgentResourceTurn(string sessionId, string text)
    {
        if (IsResourceStatusCommand(text) && resourcePreparedNotices.ContainsKey(sessionId)) preparationTurns.Add(sessionId);
        else preparationTurns.Remove(sessionId);
    }

    void ReleasePreparedWait(string sessionId, int instance)
    {
        var hadWait = agentPreparedWaiting.Remove((sessionId, instance));
        if (!hadWait) return;
        typedInto.Remove(sessionId);
        // Retry any queued unattended runs immediately on the host release signal, not on a guessed timer.
        if (!Quitting) _ = System.Windows.Application.Current?.Dispatcher.InvokeAsync(TickTasks);
    }

    /// <summary>The host answered a current suggestion request with an explicit none.</summary>
    internal void ReleaseMatchingPreparation(string sessionId, int instance)
    {
        agentResourceDiscards[sessionId] = agentResourceDiscards.GetValueOrDefault(sessionId) + 1;
        resourcePreparedNotices.Remove(sessionId);
        ReleasePreparedWait(sessionId, instance);
    }

    internal string FormatAgentResourcePreview(string sessionId)
    {
        var parts = new List<string>(4);
        // A preparation ends with its host instance, also when the thread merely exited.
        if (resourcePreparedNotices.TryGetValue(sessionId, out var prepared)
            && HostSessions.GetValueOrDefault(sessionId)?.Instance == prepared.Instance)
        {
            if (!string.IsNullOrWhiteSpace(prepared.Summary)) parts.Add(prepared.Summary);
            if (!string.IsNullOrWhiteSpace(prepared.Details)) parts.Add(prepared.Details);
        }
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

        var requestGeneration = agentResourceGenerations.GetValueOrDefault(sessionId);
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
            var sameContext = ReferenceEquals(connection, Connection)
                && connection.IsOpen
                && HostSessions.GetValueOrDefault(sessionId)?.Instance == host.Instance
                && State.Sessions.TryGetValue(sessionId, out var currentRecord)
                && currentRecord.Launch.UseRustAgent;
            var currentGeneration = agentResourceGenerations.GetValueOrDefault(sessionId);
            return ApplyResourceSuggestionsReply(
                raw,
                host.Instance,
                requestGeneration,
                sameContext,
                currentGeneration,
                cancellationToken.IsCancellationRequested || Quitting,
                () => ReleaseMatchingPreparation(sessionId, host.Instance));
        }
        catch (Exception e) when (e is IOException or HostServiceException or OperationCanceledException)
        {
            return null;
        }
    }

    internal static AgentResourceSuggestionsResult? ApplyResourceSuggestionsReply(
        JsonNode? raw,
        int instance,
        long requestGeneration,
        bool sameContext,
        long currentGeneration,
        bool cancelled,
        Action releaseMatchingNone)
    {
        if (!sameContext || currentGeneration != requestGeneration) return null;
        if (raw is not JsonObject obj) return null;
        var explicitNone = string.Equals((string?)obj["state"], "none", StringComparison.Ordinal);
        var parsed = ParseResourceSuggestions(obj, instance, requestGeneration);
        if (explicitNone) releaseMatchingNone();
        return cancelled ? null : parsed;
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
                    preparationTurns.Remove(id);
                    if (string.IsNullOrWhiteSpace(text)) resourcePreparedNotices.Remove(id);
                    else resourcePreparedNotices[id] = new PreparedNotice(instance, text);
                    ReleasePreparedWait(id, instance);
                }
                else
                {
                    preparationTurns.Add(id);
                    resourcePreparedNotices[id] = new PreparedNotice(instance, FormatPreparedNotice(data));
                }
                return true;

            case "mcp_resource":
                var attachText = FormatResourceAttachmentNotice(data);
                if (!string.IsNullOrWhiteSpace(attachText))
                    resourceAttachmentNotices[id] = AppendBoundedLine(resourceAttachmentNotices.GetValueOrDefault(id, ""), attachText);
                return true;

            case "resource_result":
                var entry = ExtractResourceResultEntry(data);
                if (!string.IsNullOrWhiteSpace(entry.Meta) || !string.IsNullOrWhiteSpace(entry.Body))
                {
                    if (!resourceResultHistory.TryGetValue(id, out var history))
                    {
                        history = new ResourceResultHistory();
                        resourceResultHistory[id] = history;
                    }
                    if (history.Metas.Count >= MaxStoredResourceResultMetas)
                    {
                        history.Metas.RemoveAt(0);
                        history.OmittedPriorCount++;
                    }
                    history.Metas.Add(entry.Meta);
                    // Only retain the latest bounded body; prior bodies are never kept in memory.
                    history.LatestBody = entry.Body.Length <= MaxResourcePreviewChars
                        ? entry.Body
                        : entry.Body[..MaxResourcePreviewChars];
                    resourceResultNotices[id] = FormatResourceResultEntries(
                        history.Metas,
                        history.LatestBody,
                        history.OmittedPriorCount);
                }
                return true;

            default:
                return false;
        }
    }

    /// <summary>Shows how a turn ended. An answer about the preparation goes to its notice, all other text to the ordinary
    /// local output.</summary>
    internal void HandleAgentDonePreview(string id, int instance, JsonObject data)
    {
        var prepared = (bool?)data["prepared"] == true;
        var aboutPreparation = preparationTurns.Remove(id);
        var local = (string?)data["local"];
        if ((string?)data["error"] is { } error) agentPreviews[id] = "Agent stopped: " + error;
        else if (aboutPreparation && local is not null)
        {
            if (prepared && resourcePreparedNotices.TryGetValue(id, out var notice))
            {
                resourcePreparedNotices[id] = notice with { Details = local };
                agentPreviews.Remove(id);
            }
            // Released before the end of the turn: the answer could still call it prepared.
            else agentPreviews[id] = PreparationReleased;
        }
        else if (local is not null) agentPreviews[id] = local;
        else agentPreviews.Remove(id);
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
        var (meta, body) = ExtractResourceResultEntry(data);
        return FormatSingleResourceResult(meta, body, MaxResourcePreviewChars);
    }

    static (string Meta, string Body) ExtractResourceResultEntry(JsonObject data)
    {
        var tool = (string?)data["tool"] ?? "resource";
        var isError = (bool?)data["is_error"] == true;
        var headerText = (string?)data["header"];
        var header = !string.IsNullOrWhiteSpace(headerText)
            ? (isError ? $"{headerText.Trim()} (error)" : headerText.Trim())
            : (isError ? $"{tool} (error)" : tool);

        var metaLines = new List<string> { header };
        if ((bool?)data["empty"] == true)
            metaLines.Add("[No content returned]");
        if ((string?)data["coverage"] is { Length: > 0 } coverage)
            metaLines.Add($"[{coverage.Trim()}]");
        if (data["saved"] is JsonObject saved)
        {
            var path = (string?)saved["path"] ?? "";
            var token = (string?)saved["readFilePath"] ?? "";
            if (!string.IsNullOrEmpty(path) || !string.IsNullOrEmpty(token))
                metaLines.Add($"[Complete result saved to {path} (Read file_path={token})]");
        }
        if (data["blobs"] is JsonArray blobs)
        {
            foreach (var node in blobs)
            {
                if (node is not JsonObject blob) continue;
                var mime = (string?)blob["mimeType"] ?? "binary";
                var path = (string?)blob["path"] ?? "";
                var token = (string?)blob["readFilePath"] ?? "";
                if (!string.IsNullOrEmpty(path) || !string.IsNullOrEmpty(token))
                    metaLines.Add($"[Saved blob ({mime}): {path} (Read file_path={token})]");
            }
        }
        if ((int?)data["blobsOmitted"] is > 0 and var blobsOmitted)
        {
            var blobsToken = (string?)data["blobsReadFilePath"];
            metaLines.Add(!string.IsNullOrWhiteSpace(blobsToken)
                ? $"[... and {blobsOmitted} more saved blob(s); full list in Read file_path={blobsToken}]"
                : $"[... and {blobsOmitted} more saved blob(s); all paths and Read tokens are in the result]");
        }
        var imageCount = data["images"] is JsonArray imageArr
            ? imageArr.Count
            : (int?)data["images"] ?? 0;
        if (imageCount > 0)
            metaLines.Add($"[{imageCount} image(s) attached for the model]");
        if ((string?)data["error"] is { Length: > 0 } errorNote)
            metaLines.Add($"[{errorNote.Trim()}]");
        if ((bool?)data["shortened"] == true)
            metaLines.Add("[Display shortened]");

        var hasStructuredBody = data.ContainsKey("body");
        var body = hasStructuredBody
            ? ((string?)data["body"] ?? "").Trim()
            : ((string?)data["text"] ?? "").Trim();
        return (string.Join("\n", metaLines), body);
    }

    static string FormatSingleResourceResult(string meta, string body, int maxChars)
    {
        const string suffix = "… [display shortened]";
        if (meta.Length > maxChars)
        {
            var cutMeta = Math.Max(0, maxChars - suffix.Length);
            return meta[..cutMeta] + suffix;
        }
        if (string.IsNullOrWhiteSpace(body))
            return meta;
        var sep = meta.Contains('\n') ? "\n" : ": ";
        if (meta.Length + sep.Length + body.Length <= maxChars)
            return meta + sep + body;
        var room = maxChars - meta.Length - sep.Length - suffix.Length;
        if (room <= 0)
        {
            if (meta.Length + 1 + suffix.Length <= maxChars)
                return meta + "\n" + suffix;
            return meta;
        }
        var cut = Math.Min(room, body.Length);
        return meta + sep + body[..cut] + suffix;
    }

    internal static string FormatResourceResultEntries(
        IReadOnlyList<string> metas,
        string latestBody,
        int omittedPrior = 0)
    {
        if (metas.Count == 0) return "";
        if (metas.Count == 1 && omittedPrior == 0)
            return FormatSingleResourceResult(metas[0], latestBody, MaxResourcePreviewChars);

        // Keep every entry's compact metadata when it fits; when metadata alone exceeds MaxResourcePreviewChars,
        // retain the latest entry plus as many earlier entries as fit (prioritizing coverage/saved tokens) and
        // prefix an explicit omitted count so earlier metadata is never dropped silently.
        var latestMeta = metas[^1];
        var priorCount = metas.Count - 1;
        var keptPrior = new List<string>(priorCount);
        var totalOmitted = omittedPrior;

        var prefixIfAllKept = omittedPrior > 0
            ? $"[{omittedPrior} earlier resource result(s) omitted; see session history]"
            : null;
        var allMetasLen = (prefixIfAllKept is null ? 0 : prefixIfAllKept.Length + 1)
            + metas.Sum(m => m.Length) + (metas.Count - 1);

        if (allMetasLen <= MaxResourcePreviewChars)
        {
            for (var i = 0; i < priorCount; i++) keptPrior.Add(metas[i]);
        }
        else
        {
            // Reserve room for an explicit omitted-count banner and the latest entry's metadata.
            const int omittedBannerReserve = 72;
            var latestBounded = latestMeta.Length <= MaxResourcePreviewChars - omittedBannerReserve
                ? latestMeta
                : FormatSingleResourceResult(latestMeta, "", Math.Max(64, MaxResourcePreviewChars - omittedBannerReserve));
            var budget = MaxResourcePreviewChars - omittedBannerReserve - latestBounded.Length - 1;
            var used = 0;

            // First pass: prioritize earlier entries with incomplete coverage, saved Read tokens, or errors.
            var critical = new List<int>();
            var ordinary = new List<int>();
            for (var i = 0; i < priorCount; i++)
            {
                var m = metas[i];
                if (m.Contains("Incomplete, failed servers:") || m.Contains("Read file_path=") || m.Contains("(error)"))
                    critical.Add(i);
                else
                    ordinary.Add(i);
            }
            var selected = new HashSet<int>();
            foreach (var idx in critical.Concat(ordinary.AsEnumerable().Reverse()))
            {
                var cost = metas[idx].Length + 1;
                if (used + cost <= budget)
                {
                    used += cost;
                    selected.Add(idx);
                }
            }
            for (var i = 0; i < priorCount; i++)
            {
                if (selected.Contains(i))
                    keptPrior.Add(metas[i]);
                else
                    totalOmitted++;
            }
            latestMeta = latestBounded;
        }

        var lines = new List<string>(keptPrior.Count + 2);
        if (totalOmitted > 0)
            lines.Add($"[{totalOmitted} earlier resource result(s) omitted; see session history]");
        lines.AddRange(keptPrior);

        var usedBeforeLatest = lines.Count == 0 ? 0 : lines.Sum(l => l.Length) + lines.Count;
        var roomForLatest = MaxResourcePreviewChars - usedBeforeLatest;
        if (roomForLatest <= latestMeta.Length)
        {
            lines.Add(FormatSingleResourceResult(latestMeta, "", Math.Max(0, roomForLatest)));
        }
        else
        {
            lines.Add(FormatSingleResourceResult(latestMeta, latestBody, roomForLatest));
        }
        return string.Join("\n", lines);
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
