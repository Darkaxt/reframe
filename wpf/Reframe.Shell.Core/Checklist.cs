using System.Globalization;
using System.Text.Json;

namespace Reframe.Shell.Core;

public enum StepState { Pending, Running, Done }

/// <summary>One step of the agent's list. Took is how long it was worked on, when both ends were seen.</summary>
public sealed record ChecklistStep(string Id, string Text, string Doing, StepState State, DateTimeOffset? Since = null, TimeSpan? Took = null);

/// <summary>The task list the agent keeps (Claude Code's TaskCreate and TaskUpdate), as the whole transcript tells it. Feed it
/// every line in order, all at once or as they come: the outcome is the same. A change counts once its result says it was
/// made. Lines that cannot matter are not parsed.</summary>
public sealed class Checklist
{
    readonly List<ChecklistStep> steps = [];
    // The calls whose result has not come: what they ask for.
    readonly Dictionary<string, JsonElement> asked = new(StringComparer.Ordinal);
    bool over;

    /// <summary>The steps in their order; none when there is no list, or a finished one you have written after.</summary>
    public IReadOnlyList<ChecklistStep> Steps => over ? [] : steps.ToArray();

    public void Line(ReadOnlySpan<byte> line)
    {
        var finished = !over && steps.Count > 0 && steps.TrueForAll(s => s.State == StepState.Done);
        if (line.IndexOf("\"TaskCreate\""u8) < 0 && line.IndexOf("\"TaskUpdate\""u8) < 0
            && !(asked.Count > 0 && line.IndexOf("\"tool_use_id\""u8) >= 0)
            && !(finished && (line.IndexOf("\"user\""u8) >= 0 || line.IndexOf("\"queued_command\""u8) >= 0))) return;
        try
        {
            var reader = new Utf8JsonReader(line);
            using var doc = JsonDocument.ParseValue(ref reader);
            Read(doc.RootElement);
        }
        catch (JsonException) { }
    }

    void Read(JsonElement root)
    {
        // A subagent's list is its own.
        if (root.ValueKind != JsonValueKind.Object || root.TryGetProperty("isSidechain", out var side) && side.ValueKind == JsonValueKind.True) return;
        var type = Text(root, "type");
        if (type is not ("assistant" or "user"))
        {
            if (type == "attachment" && root.TryGetProperty("attachment", out var held) && Text(held, "type") == "queued_command" && Text(held, "commandMode") == "prompt") Spoke();
            return;
        }
        if (!root.TryGetProperty("message", out var message) || message.ValueKind != JsonValueKind.Object || !message.TryGetProperty("content", out var content)) return;
        if (content.ValueKind != JsonValueKind.Array)
        {
            if (type == "user" && !Meta(root)) Spoke();
            return;
        }
        var answered = false;
        foreach (var block in content.EnumerateArray())
            switch (Text(block, "type"))
            {
                case "tool_use" when Text(block, "name") is "TaskCreate" or "TaskUpdate" && Text(block, "id") is { } id && block.TryGetProperty("input", out _):
                    asked[id] = block.Clone();
                    break;
                case "tool_result":
                    answered = true;
                    if (Text(block, "tool_use_id") is { } of && asked.Remove(of, out var call)
                        && !(block.TryGetProperty("is_error", out var bad) && bad.ValueKind == JsonValueKind.True)) Made(call, root, block);
                    break;
            }
        if (type == "user" && !answered && !Meta(root)) Spoke();
    }

    static bool Meta(JsonElement root) => root.TryGetProperty("isMeta", out var meta) && meta.ValueKind == JsonValueKind.True;

    void Spoke()
    {
        if (steps.Count > 0 && steps.TrueForAll(s => s.State == StepState.Done)) over = true;
    }

    void Made(JsonElement call, JsonElement root, JsonElement block)
    {
        var input = call.GetProperty("input");
        var result = root.TryGetProperty("toolUseResult", out var r) || root.TryGetProperty("tool_use_result", out r) ? r : default;
        var at = DateTimeOffset.TryParse(Text(root, "timestamp"), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var when) ? when : (DateTimeOffset?)null;
        if (Text(call, "name") == "TaskCreate")
        {
            var id = result.ValueKind == JsonValueKind.Object && result.TryGetProperty("task", out var task) ? Text(task, "id") : Number(block);
            if (id is null) return;
            // The client counts from 1 again, or a finished list is followed by more: a new list.
            if (over || steps.Exists(s => s.Id == id)) steps.Clear();
            over = false;
            var text = Text(input, "subject") ?? "";
            steps.Add(new ChecklistStep(id, text, Text(input, "activeForm") ?? text, StepState.Pending));
            return;
        }
        if (result.ValueKind == JsonValueKind.Object && result.TryGetProperty("success", out var done) && done.ValueKind == JsonValueKind.False) return;
        var place = steps.FindIndex(s => s.Id == (Text(input, "taskId") ?? ""));
        if (place < 0) return;
        var step = steps[place];
        if (Text(input, "subject") is { } renamed) step = step with { Text = renamed };
        if (Text(input, "activeForm") is { } doing) step = step with { Doing = doing };
        switch (Text(input, "status"))
        {
            case "deleted":
                steps.RemoveAt(place);
                return;
            case "in_progress" when step.State != StepState.Running:
                step = step with { State = StepState.Running, Since = at, Took = null };
                break;
            case "completed" when step.State != StepState.Done:
                step = step with { State = StepState.Done, Took = step.State == StepState.Running && at - step.Since is { Ticks: >= 0 } took ? took : null };
                break;
            case "pending":
                step = step with { State = StepState.Pending, Since = null, Took = null };
                break;
        }
        steps[place] = step;
        // A step of a finished list is worked on again: the list is back.
        if (step.State != StepState.Done) over = false;
    }

    /// <summary>"Task #3 created successfully: …"</summary>
    static string? Number(JsonElement block)
    {
        var said = Text(block, "content") ?? (block.TryGetProperty("content", out var parts) && parts.ValueKind == JsonValueKind.Array && parts.GetArrayLength() > 0 ? Text(parts[0], "text") : null);
        if (said is null || said.IndexOf('#') is not (>= 0 and var mark)) return null;
        var digits = new string([.. said.Skip(mark + 1).TakeWhile(char.IsAsciiDigit)]);
        return digits.Length > 0 ? digits : null;
    }

    static string? Text(JsonElement e, string name) =>
        e.ValueKind == JsonValueKind.Object && e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;
}
