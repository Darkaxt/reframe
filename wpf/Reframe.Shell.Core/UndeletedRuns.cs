using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>A finished scheduled run's thread that could not be deleted.</summary>
/// <param name="Failures">In a row.</param>
/// <param name="Told">The reasons (<see cref="RetireFailure.Key"/>) the user was told of.</param>
/// <param name="Since">When the user was first told (ms since 1970).</param>
/// <param name="Dismissed">The user dismissed the warning.</param>
public sealed record UndeletedRun(string Id, string Name, int Failures, string Reason, List<string> Told, long Since = 0, bool Dismissed = false)
{
    public string Message => $"“{Name}”, the thread of a finished scheduled run, could not be deleted {Failures} times in a row. {Reason} Reframe tries again every hour.";
}

/// <summary>The threads of finished scheduled runs that could not be deleted, kept in a file of the profile: they are tried again
/// every hour, and the user is told once per thread and reason, after <see cref="TellAfter"/> failures in a row.</summary>
public sealed class UndeletedRuns(string file)
{
    public const int TellAfter = 3;

    readonly Dictionary<string, UndeletedRun> runs = Load(file);

    /// <summary>Those the user was told of and has not dismissed.</summary>
    public IEnumerable<UndeletedRun> Shown => runs.Values.Where(r => r.Told.Count > 0 && !r.Dismissed);

    public IReadOnlyCollection<string> Ids => [.. runs.Keys];

    /// <summary>One more failure; <c>Tell</c> when the user is to be told now.</summary>
    public (UndeletedRun Run, bool Tell) Failed(string id, string name, RetireFailure failure, long now)
    {
        var before = runs.GetValueOrDefault(id);
        var failures = (before?.Failures ?? 0) + 1;
        var told = before?.Told ?? [];
        var tell = failures >= TellAfter && !told.Contains(failure.Key);
        var run = new UndeletedRun(id, name, failures, failure.Text, tell ? [.. told, failure.Key] : told,
            before is { Since: > 0 } ? before.Since : tell ? now : 0, before is { Dismissed: true } && !tell);
        runs[id] = run;
        Save();
        return (run, tell);
    }

    /// <summary>It is deleted, or no longer a run's thread.</summary>
    public bool Over(string id)
    {
        if (!runs.Remove(id)) return false;
        Save();
        return true;
    }

    public void Dismiss(string id)
    {
        if (runs.GetValueOrDefault(id) is not { } run) return;
        runs[id] = run with { Dismissed = true };
        Save();
    }

    /// <summary>A file that cannot be written: the next failure writes it.</summary>
    void Save()
    {
        try
        {
            if (runs.Count == 0)
            {
                File.Delete(file);
                return;
            }
            var temp = file + ".tmp";
            File.WriteAllText(temp, JsonSerializer.Serialize(runs.Values));
            File.Move(temp, file, overwrite: true);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            System.Diagnostics.Trace.WriteLine($"undeleted runs not saved: {e.Message}");
        }
    }

    static Dictionary<string, UndeletedRun> Load(string file)
    {
        try
        {
            return File.Exists(file)
                ? (JsonSerializer.Deserialize<List<UndeletedRun>>(File.ReadAllText(file)) ?? []).Where(r => r is { Id: not null, Told: not null }).ToDictionary(r => r.Id)
                : [];
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException or ArgumentException)
        {
            return [];
        }
    }
}
