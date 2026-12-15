using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>Claude Code keeps durable cron jobs (CronCreate) per folder, in <c>.claude/scheduled_tasks.json</c>, and
/// reframe-host tags each with the thread that made it (cron.rs). A job outlives its thread when the thread is deleted
/// (a task run's thread, deleted after its run, leaving a watchdog job behind): it then fires in the folder's other
/// threads, which cannot hand it to anyone. Such a job is taken out of the file, as CronDelete would.</summary>
public static class OrphanCronJobs
{
    public const string TagStart = "[Reframe: a scheduled job of the thread ";

    /// <summary>The file's text without the jobs <paramref name="ownerId"/> made, and their ids; (null, []) when it has
    /// none (or is not the file Claude Code writes), so nothing is written.</summary>
    public static (string? Text, IReadOnlyList<string> Removed) Without(string text, string ownerId)
    {
        JsonNode? root;
        try { root = JsonNode.Parse(text); }
        catch (JsonException) { return (null, []); }
        if (root is not JsonObject file || file["tasks"] is not JsonArray tasks) return (null, []);
        var tag = TagStart + ownerId + "]";
        var gone = tasks.Where(t => t?["prompt"] is JsonValue p && p.TryGetValue<string>(out var prompt) && prompt.TrimStart().StartsWith(tag, StringComparison.Ordinal)).ToList();
        if (gone.Count == 0) return (null, []);
        var removed = gone.Select(t => t?["id"] is JsonValue id && id.TryGetValue<string>(out var s) ? s : "?").ToList();
        foreach (var job in gone) tasks.Remove(job);
        return (file.ToJsonString(new JsonSerializerOptions { WriteIndented = true }), removed);
    }
}
