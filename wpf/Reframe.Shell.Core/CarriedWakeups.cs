using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>The wake-ups of threads whose client was started anew, which Reframe gives at their time: kept over a stop of Reframe, as the client does not
/// know of them any more (#1018). One that was given meanwhile is found in its thread's conversation and not given again.</summary>
public static class CarriedWakeups
{
    public const string FileName = "carried-wakeups.json";

    public static Dictionary<string, Wakeup> Load(string file)
    {
        try
        {
            return JsonSerializer.Deserialize<Dictionary<string, Wakeup>>(File.ReadAllText(file)) ?? [];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or NotSupportedException)
        {
            return [];
        }
    }

    /// <summary>The wake-up is Reframe's from before its thread's client is ended, so that a stop at any moment of the replacement keeps it (#1027).</summary>
    /// <returns>One carried for the thread already, for <see cref="Replaced"/>.</returns>
    public static Wakeup? Replacing(IDictionary<string, Wakeup> all, string id, Wakeup? wake)
    {
        all.TryGetValue(id, out var earlier);
        if (wake is not null) all[id] = wake;
        return earlier;
    }

    /// <summary>The replacement ended. The wake-up stays when the thread runs again, and when Reframe stops, whose next start finds out; else it is as it
    /// was before. A newer one is left alone.</summary>
    public static void Replaced(IDictionary<string, Wakeup> all, string id, Wakeup? wake, Wakeup? earlier, bool runs, bool stops)
    {
        if (wake is null || runs || stops || !all.TryGetValue(id, out var now) || now != wake) return;
        if (earlier is null) all.Remove(id);
        else all[id] = earlier;
    }

    public static void Save(string file, IReadOnlyDictionary<string, Wakeup> wakeups)
    {
        if (wakeups.Count == 0)
        {
            File.Delete(file);
            return;
        }
        var temp = file + ".tmp";
        File.WriteAllText(temp, JsonSerializer.Serialize(wakeups));
        File.Move(temp, file, overwrite: true);
    }
}
