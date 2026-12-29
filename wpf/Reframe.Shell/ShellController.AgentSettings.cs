using System.IO;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A model or effort change ends an MCP preparation, which was approved for the previous one (#386 R9/R10, #1005).</summary>
internal static class AgentSettingsChange
{
    /// <summary>Takes the new settings and calls <paramref name="discard"/> with nothing awaited in between, so every later
    /// submission reaches the host after the release. <paramref name="discard"/> returns null once nothing prepared earlier
    /// can still be used, otherwise the problem; the previous settings are then restored. Null when the change holds.</summary>
    public static async Task<string?> ApplyAsync(LaunchOptions launch, string? model, string? effort, Func<Task<string?>> discard)
    {
        var before = (launch.Model, launch.Effort);
        (launch.Model, launch.Effort) = (model, effort);
        if (await discard() is not { } problem) return null;
        if (launch.Model == model && launch.Effort == effort) (launch.Model, launch.Effort) = before;
        return "not changed: prepared MCP resources could not be released: " + problem;
    }

    /// <summary>Only an explicit true confirms the release.</summary>
    public static string? Problem(JsonNode? reply) =>
        reply is JsonValue value && value.TryGetValue<bool>(out var released) && released ? null : "the host did not confirm it";
}

sealed partial class ShellController
{
    readonly HashSet<string> agentSettingsChanging = [];
    // Counts release requests only. Every other generation change has its own signal that ends a wait.
    readonly Dictionary<string, long> agentResourceDiscards = [];

    /// <summary>Releases what the thread has prepared, a preparation still running included, and lets waiting messages go
    /// on. The generation changes before the request, so open suggestions and an unconfirmed selection are void at once.
    /// Null on success, also when the thread is not open: nothing is prepared then.</summary>
    async Task<string?> DiscardAgentResourcesAsync(SessionRecord record, HostConnection connection)
    {
        var id = record.Id;
        if (!HostSessions.TryGetValue(id, out var host)) return null;
        var generation = BumpResourceGeneration(id);
        agentResourceDiscards[id] = agentResourceDiscards.GetValueOrDefault(id) + 1;
        // A replaced instance or a closed connection took its preparation with it.
        bool Current() => ReferenceEquals(connection, Connection) && connection.IsOpen
            && HostSessions.GetValueOrDefault(id)?.Instance == host.Instance;
        string? problem;
        try
        {
            problem = AgentSettingsChange.Problem(await connection.CallAsync("agent", "discardResources", new JsonObject
            {
                ["sessionId"] = id, ["instance"] = host.Instance, ["conversation"] = record.ClaudeSessionId,
                ["cwd"] = record.Cwd, ["profile"] = App.ProfileDir,
            }));
        }
        catch (Exception e) when (e is IOException or HostServiceException) { problem = e.Message; }
        if (!Current()) return null;
        if (problem is not null)
        {
            Log($"Agent discardResources: {problem}");
            return problem;
        }
        // A newer event already replaced the notice.
        if (agentResourceGenerations.GetValueOrDefault(id) == generation) resourcePreparedNotices.Remove(id);
        ReleasePreparedWait(id, host.Instance);
        return null;
    }
}
