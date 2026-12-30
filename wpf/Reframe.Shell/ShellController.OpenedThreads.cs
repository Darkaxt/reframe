using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A thread another session opened with open_thread must not fail unseen: when its first request ends in an API error
/// (an unknown model, a refused key) the opener is told what happened and the user gets a notification. Watched for three
/// minutes after the thread opens.</summary>
sealed partial class ShellController
{
    async Task WatchOpenedThreadAsync(string openerId, string name)
    {
        var record = State.Sessions.Values.FirstOrDefault(r => r.OpenedBy == openerId && r.Name == name);
        // agy keeps no Claude transcript: nothing to find under ~/.claude/projects for a Gemini thread.
        if (record is null || record.Launch.Provider == "gemini" || record.ClaudeSessionId is not { Length: > 0 } transcriptId) return;
        string? file = null;
        var until = DateTime.UtcNow.AddMinutes(3);
        while (DateTime.UtcNow < until && !Quitting && State.Sessions.ContainsKey(record.Id))
        {
            await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(5));
            // The folder scan and the read run off the UI thread: a long transcript or a slow disk must not hold the window.
            var known = file;
            var (found, lines) = await System.Threading.Tasks.Task.Run(() => ReadOpenedTranscript(known ?? FindTranscript(transcriptId)));
            file = found;
            if (lines is null) continue;
            var (state, error) = OpenedThreadCheck.Check(lines);
            if (state == OpenedThreadState.Working) return;
            if (state != OpenedThreadState.Failed || error is null) continue;
            if (OpenedThreadCheck.Substitute(error, record.Launch.Model) is { } better && OpenedThreadCheck.FirstPrompt(lines) is { Length: > 0 } task)
            {
                var bad = record.Launch.Model!;
                System.Diagnostics.Trace.WriteLine($"threads: \"{name}\" had the unknown model {bad}; moving it to {better}");
                record.Launch.Model = better;
                var defaults = State.Preferences.ProviderDefaults;
                foreach (var set in new[] { defaults?.Chatgpt, defaults?.Anthropic })
                    if (set is not null && set.Model == bad) set.Model = better;
                Saved();
                await TypeAfterAsync(record.Id, task, async () =>
                {
                    await TypeIntoAsync(record.Id, "/model " + better);
                    await System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(2));
                });
                if (State.Sessions.ContainsKey(openerId)) await TypeIntoAsync(openerId, OpenedThreadCheck.Recovered(name, bad, better));
                return;
            }
            System.Diagnostics.Trace.WriteLine($"threads: \"{name}\" failed at its first request; telling {openerId}");
            NotifyStoppedNow(record.Id, $"Thread failed: {name}", error.Length > 200 ? error[..200] + "…" : error);
            if (State.Sessions.ContainsKey(openerId)
                && ClaimFailureNotice(record, openerId, error, isParent: true, lastTurn: null, () => OpenedThreadCheck.Report(name, record.Launch.Model, error)) is { } notice)
                await TypeIntoAsync(openerId, notice);
            return;
        }
    }

    static (string? File, string[]? Lines) ReadOpenedTranscript(string? file)
    {
        if (file is null) return (null, null);
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            using var reader = new StreamReader(stream);
            return (file, reader.ReadToEnd().Split('\n'));
        }
        catch (IOException)
        {
            return (file, null);
        }
    }

    static string? FindTranscript(string claudeSessionId)
    {
        try
        {
            var projects = Path.Combine(ClaudeRegistry.Home(), "projects");
            if (!Directory.Exists(projects)) return null;
            foreach (var dir in Directory.EnumerateDirectories(projects))
            {
                var candidate = Path.Combine(dir, claudeSessionId + ".jsonl");
                if (File.Exists(candidate)) return candidate;
            }
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
        return null;
    }
}
