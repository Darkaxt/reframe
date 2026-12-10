using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>A wake-up a Claude Code thread scheduled for itself (its ScheduleWakeup tool): when, why, and what it then
/// does (the prompt it gave).</summary>
public sealed record Wakeup(DateTimeOffset At, string? Reason, string? Prompt = null);

/// <summary>
/// Claude Code's ScheduleWakeup runs no process, so a thread waiting on one reads as idle ("Ready"). Its transcript has
/// the call: the last accepted one (not refused, not <c>stop</c>) from the transcript's tail says when it wakes, which
/// the shell shows as the display status "scheduled" while the thread is idle and the time is ahead. Read only.
/// </summary>
public static class Wakeups
{
    /// <summary>How much of the transcript's end is read: the call is in the turn that just ended.</summary>
    public const int TailBytes = 512 * 1024;

    public static Wakeup? FromTranscript(string file, DateTimeOffset now)
    {
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var start = Math.Max(0, stream.Length - TailBytes);
            stream.Seek(start, SeekOrigin.Begin);
            using var reader = new StreamReader(stream, Encoding.UTF8);
            var lines = reader.ReadToEnd().Split('\n');
            // A tail starting mid-line drops that line.
            return Pending(start > 0 ? lines.Skip(1) : lines, now);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    public static Wakeup? Pending(IEnumerable<string> lines, DateTimeOffset now)
    {
        // Call id → its wake-up (null for stop); the last call decides, a refused one does not count.
        var calls = new List<(string Id, Wakeup? Wake)>();
        var refused = new HashSet<string>();
        foreach (var line in lines)
        {
            if (!line.Contains("ScheduleWakeup", StringComparison.Ordinal) && !line.Contains("\"tool_result\"", StringComparison.Ordinal)) continue;
            JsonNode? entry;
            try
            {
                entry = JsonNode.Parse(line);
            }
            catch (JsonException)
            {
                continue;
            }
            if (entry?["message"]?["content"] is not JsonArray content) continue;
            foreach (var part in content.OfType<JsonObject>())
            {
                var type = Str(part["type"]);
                if (type == "tool_use" && Str(part["name"]) == "ScheduleWakeup" && Str(part["id"]) is { } id)
                {
                    var input = part["input"] as JsonObject;
                    var stop = input?["stop"] is JsonValue s && s.TryGetValue<bool>(out var b) && b;
                    var delay = input?["delaySeconds"] is JsonValue d && d.TryGetValue<double>(out var seconds) ? seconds : (double?)null;
                    var at = DateTimeOffset.TryParse(Str(entry["timestamp"]), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var t) ? t : (DateTimeOffset?)null;
                    calls.Add((id, stop || delay is null || at is null ? null : new Wakeup(at.Value.AddSeconds(delay.Value), Str(input?["reason"]), Str(input?["prompt"]))));
                }
                else if (type == "tool_result" && part["is_error"] is JsonValue e && e.TryGetValue<bool>(out var error) && error && Str(part["tool_use_id"]) is { } refusedId)
                    refused.Add(refusedId);
            }
        }
        var last = calls.LastOrDefault(c => !refused.Contains(c.Id));
        return last.Wake is { } wake && wake.At > now ? wake : null;
    }

    /// <summary>When the transcript's last entry was written (its tail read); null when none can be read.</summary>
    public static DateTimeOffset? LastEntryAt(string file)
    {
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            stream.Seek(Math.Max(0, stream.Length - 64 * 1024), SeekOrigin.Begin);
            using var reader = new StreamReader(stream, Encoding.UTF8);
            DateTimeOffset? last = null;
            foreach (var line in reader.ReadToEnd().Split('\n'))
            {
                if (!line.Contains("\"timestamp\"", StringComparison.Ordinal)) continue;
                JsonNode? entry;
                try
                {
                    entry = JsonNode.Parse(line);
                }
                catch (JsonException)
                {
                    continue;
                }
                if (Str(entry?["timestamp"]) is { } stamp
                    && DateTimeOffset.TryParse(stamp, CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var t) && (last is null || t > last)) last = t;
            }
            return last;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>What Reframe types into a thread whose wake-up it carried over a client move: a slash command (a /loop
    /// prompt) as it is, anything else under a line saying why it comes; a /loop sentinel prompt becomes "go on".</summary>
    public static string CarriedPrompt(Wakeup wake)
    {
        var prompt = wake.Prompt?.Trim();
        if (prompt is { Length: > 0 } && prompt.StartsWith('/')) return prompt;
        if (prompt is null or { Length: 0 } || prompt.StartsWith("<<", StringComparison.Ordinal))
            prompt = "Continue the loop or task this wake-up was for.";
        var why = wake.Reason is { Length: > 0 } r ? $" ({r.Trim()})" : "";
        return $"[Reframe: the wake-up you scheduled{why}. Your thread moved to a new Claude client meanwhile, which drops scheduled wake-ups, so Reframe delivers it.]\n{prompt}";
    }

    /// <summary>"Wakes at 18:20 · why" (local time; the day too when it is not today).</summary>
    public static string Text(Wakeup wake, DateTimeOffset now)
    {
        var local = wake.At.ToLocalTime();
        var when = local.Date == now.ToLocalTime().Date ? local.ToString("HH:mm", CultureInfo.InvariantCulture) : local.ToString("ddd HH:mm", CultureInfo.InvariantCulture);
        return string.IsNullOrWhiteSpace(wake.Reason) ? $"Wakes at {when}" : $"Wakes at {when} · {wake.Reason!.Trim()}";
    }

    static string? Str(JsonNode? node) => node is JsonValue v && v.TryGetValue<string>(out var s) ? s : null;
}
