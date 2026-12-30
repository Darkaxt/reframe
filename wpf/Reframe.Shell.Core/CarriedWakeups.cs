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
