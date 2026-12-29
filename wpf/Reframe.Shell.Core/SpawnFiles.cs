using System.Text.Json.Nodes;

namespace Reframe.Shell.Core;

/// <summary>The files a session needs written before it starts (<see cref="SpawnPlans.Plan"/>).</summary>
public static class SpawnFiles
{
    /// <summary>Writes them. One that is required and cannot be written fails the start. One the session can do without
    /// does not, whatever is wrong with it: the plan's environment becomes what it is without that file. Returns what the
    /// log should say about those.</summary>
    public static async Task<IReadOnlyList<string>> WriteAsync(SpawnPlans.Plan plan)
    {
        if (plan.SettingsFile is { } settings && plan.SettingsContent is { } content) await WriteAsync(settings, content);
        var notes = new List<string>();
        foreach (var (file, text, without) in plan.Files)
        {
            try
            {
                await WriteAsync(file, text);
            }
            catch (Exception e) when (without is not null)
            {
                foreach (var (name, value) in without)
                {
                    if (value is null) plan.Env.Remove(name);
                    else plan.Env[name] = value.DeepClone();
                }
                notes.Add($"starts without {Path.GetFileName(file)}: {e.Message}");
            }
        }
        return notes;
    }

    static async Task WriteAsync(string file, string text)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        await File.WriteAllTextAsync(file, text);
    }
}
