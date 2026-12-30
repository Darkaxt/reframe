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
                // Since when the user's Pause holds it: what others send it waits until Continue.
                ["paused"] = Pauses.Iso(r.PausedAt),
                // What it waits for (monitor, or a one-time task of its own that is due soon): it goes on by itself then.
                ["waitsFor"] = WaitOf(r.Id) is { } wait ? new JsonObject { ["text"] = wait.What, ["since"] = Waits.Iso(wait.Since) } : null,
                // The API error its last turn ended in, until its next turn.
                ["turnError"] = TurnFailureOf(r.Id)?.ToJson(),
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
                ["delivers"] = r.Delivers,
                // The new_chat task it is one run of.
                ["runOf"] = r.RunOf,
            });
        }
        // Providers whose sign-in is lost: request_worker and request_audit give them nothing.
        var signedOut = new JsonArray();
        var now = DateTimeOffset.Now;
        if (signInHold.Holds(now)) signedOut.Add("openai");
        if (claudeSignInHold.Holds(now)) signedOut.Add("claude");
        if (geminiSignInHold.Holds(now)) signedOut.Add("gemini");
        var body = signedOut.ToJsonString() + list.ToJsonString();
        var text = new JsonObject { ["updated"] = DateTimeOffset.Now.ToString("O"), ["signedOut"] = signedOut, ["threads"] = list };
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

    /// <summary>Removes the files of threads that are neither in the list, nor run in a host, nor are being started (<see cref="ThreadLeftovers"/>).</summary>
    void PruneHooks()
    {
        var known = State.Sessions.Keys.Concat(HostSessions.Keys).Concat(startsPending).ToHashSet(StringComparer.OrdinalIgnoreCase);
        _ = System.Threading.Tasks.Task.Run(() =>
        {
            foreach (var folder in new[] { HooksDir, ThreadFactsDir })
                if (ThreadLeftovers.Prune(folder, known, DateTime.UtcNow) is > 0 and var removed)
                    System.Diagnostics.Trace.WriteLine($"{Path.GetFileName(folder)}: removed {removed} of threads no longer in Reframe");
        });
    }
}
