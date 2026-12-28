using System.IO;
using System.Text.Json;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>The thread map: <c>ProfileDir\threads.json</c>, each thread Reframe has with its name, provider, model,
/// conversation id, client pid (while it runs), status and folders, rewritten at the start, before anything resumes, and when it changes (at each tasks tick).
/// The thread tools' list_threads reads it, and so can any tool (a client's REFRAME_SESSION is the thread's id; an agy
/// client runs in its hook folder). Also the hook files of threads Reframe no longer has are removed.</summary>
sealed partial class ShellController
{
    public static string ThreadMapFile => Path.Combine(App.ProfileDir, "threads.json");
    static string HooksDir => Path.Combine(App.ProfileDir, "hooks");
    static string ThreadFactsDir => Path.Combine(App.ProfileDir, "thread-facts");
    string? writtenMap;

    void WriteThreadMap()
    {
        if (!Writable) return;
        var list = new JsonArray();
        foreach (var r in State.Sessions.Values.OrderBy(r => StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd), StringComparer.OrdinalIgnoreCase))
        {
            var runs = Runs(r.Id);
            var agy = Path.Combine(HooksDir, r.Id + "-agy");
            list.Add(new JsonObject
            {
                ["name"] = StateValues.SessionLabel(r.Name, r.ClaudeName, r.Cwd),
                ["id"] = r.Id,
                ["provider"] = ToolProvider(r),
                ["model"] = r.Launch.Model,
                // null: the provider's default effort.
                ["effort"] = r.Launch.Effort,
                ["conversationId"] = string.IsNullOrEmpty(r.ClaudeSessionId) ? null : r.ClaudeSessionId,
                ["pid"] = runs && r.Pid is { } pid ? JsonValue.Create((long)pid) : null,
                ["status"] = runs ? StatusOf(r.Id) : "ended",
                ["lifecycle"] = r.Lifecycle,
                ["folder"] = r.Cwd,
                ["hookFolder"] = Directory.Exists(agy) ? agy : null,
                ["openedBy"] = r.OpenedBy,
                // The thread it is listed under (its working parent), null at the top level: request_audit takes a thread
                // the user moved there for a manager.
                ["parent"] = SidebarDrop.ShownParent(r, State.Sessions),
                // false: "name" is the folder's leaf, the thread has no name of its own.
                ["named"] = !string.IsNullOrWhiteSpace(r.Name) || !string.IsNullOrWhiteSpace(r.ClaudeName),
                ["role"] = r.Role,
                ["why"] = r.Why,
                // The new_chat task it is one run of.
                ["runOf"] = r.RunOf,
            });
        }
        var text = new JsonObject { ["updated"] = DateTimeOffset.Now.ToString("O"), ["threads"] = list };
        var body = list.ToJsonString();
        if (body == writtenMap) return;
        try
        {
            var temp = ThreadMapFile + ".tmp";
            File.WriteAllText(temp, text.ToJsonString(new JsonSerializerOptions { WriteIndented = true }));
            File.Move(temp, ThreadMapFile, overwrite: true);
            writtenMap = body;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            TaskLog($"thread map not written: {e.Message}");
        }
    }

    /// <summary>Removes the hook files (<c>&lt;id&gt;.json</c>, an agy thread's <c>&lt;id&gt;-agy</c> folder) and compaction
    /// logs (reframe-host's thread_facts) of threads Reframe no longer has, untouched for an hour (a thread being created
    /// is not caught).</summary>
    static void PruneHooks(IReadOnlySet<string> known)
    {
        PruneThreadFiles(HooksDir, known);
        PruneThreadFiles(ThreadFactsDir, known);
    }

    static void PruneThreadFiles(string folder, IReadOnlySet<string> known)
    {
        if (!Directory.Exists(folder)) return;
        var before = DateTime.UtcNow.AddHours(-1);
        var removed = 0;
        try
        {
            foreach (var entry in Directory.EnumerateFileSystemEntries(folder))
            {
                var leaf = Path.GetFileName(entry);
                var id = leaf.EndsWith(".json", StringComparison.OrdinalIgnoreCase) ? leaf[..^5] : leaf.EndsWith("-agy", StringComparison.Ordinal) ? leaf[..^4]
                    : leaf.EndsWith("-skills.md", StringComparison.Ordinal) ? leaf[..^10] : null;
                if (id is null || !Guid.TryParse(id, out _) || known.Contains(id)) continue;
                try
                {
                    if (File.Exists(entry))
                    {
                        if (File.GetLastWriteTimeUtc(entry) > before) continue;
                        File.Delete(entry);
                    }
                    else
                    {
                        if (Directory.GetLastWriteTimeUtc(entry) > before) continue;
                        Directory.Delete(entry, recursive: true);
                    }
                    removed++;
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
        if (removed > 0) System.Diagnostics.Trace.WriteLine($"{Path.GetFileName(folder)}: removed {removed} of threads no longer in Reframe");
    }
}
