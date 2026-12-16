using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>The prompts holding what the user wrote and did not send, kept across a restart of the shell: the sessions
/// run on in the host with their prompts, and the new shell must not type a message (and Enter) into one of them.
/// Each is bound to the session's process, so a session started again (an empty prompt) is not held.</summary>
public static class UnsentDrafts
{
    public const string FileName = "unsent-prompts.json";

    public sealed record Entry(string SessionId, int Pid);

    /// <summary>Replaces the file with <paramref name="entries"/> (none: the file goes).</summary>
    public static void Save(string file, IReadOnlyCollection<Entry> entries)
    {
        if (entries.Count == 0)
        {
            File.Delete(file);
            return;
        }
        var temp = file + $".{Environment.ProcessId}.tmp";
        File.WriteAllText(temp, JsonSerializer.Serialize(entries.Select(e => new { sessionId = e.SessionId, pid = e.Pid })));
        File.Move(temp, file, true);
    }

    /// <summary>The entries kept (none when there is no readable file), and the file taken away: they hold once.</summary>
    public static List<Entry> Take(string file)
    {
        var entries = new List<Entry>();
        try
        {
            using (var doc = JsonDocument.Parse(File.ReadAllText(file)))
                foreach (var item in doc.RootElement.EnumerateArray())
                    if (item.TryGetProperty("sessionId", out var id) && id.ValueKind == JsonValueKind.String
                        && item.TryGetProperty("pid", out var pid) && pid.TryGetInt32(out var number) && number > 0)
                        entries.Add(new Entry(id.GetString()!, number));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or InvalidOperationException)
        {
            // None kept, or not readable: nothing is held.
        }
        try
        {
            File.Delete(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
        }
        return entries;
    }
}
