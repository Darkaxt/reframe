using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>A new Claude client adopted (client-adoption.json rewritten by adopt-client.ps1) reaches the threads already
/// running, as a Reframe update reaches its windows: each live Claude or ChatGPT thread whose client is not the adopted
/// one for its provider is restarted on it with the same conversation (resumed) in the same tile, at a moment it would
/// not notice. That is when it has been idle a while: not working, not running background commands or monitors, not
/// waiting on a wake-up it scheduled, not asking a permission or a question, nobody typing in it or looking at its
/// tile, no message about to be typed in. Ended threads start on the adopted client anyway. Once no thread runs an
/// older client, adopt-client.ps1 -GcOnly frees the old client folders.</summary>
sealed partial class ShellController
{
    /// <summary>How long a thread stays idle, its client outdated, before it is moved.</summary>
    static readonly TimeSpan ClientMoveIdle = TimeSpan.FromSeconds(30);
    /// <summary>No move within this long of the user's last key in the thread.</summary>
    static readonly TimeSpan ClientMoveAfterKeys = TimeSpan.FromMinutes(2);
    /// <summary>A thread with a wake-up scheduled moves only this long or more before it: Reframe carries the wake-up
    /// over (Claude Code keeps it in the process alone) and delivers it this long after its time unless the thread woke.</summary>
    static readonly TimeSpan ClientMoveBeforeWake = TimeSpan.FromMinutes(2);
    static readonly TimeSpan CarriedWakeGrace = TimeSpan.FromSeconds(15);

    string? adoptionFile;
    DateTime adoptionWritten;
    string? adoptedVersion;
    string? adoptedSha;
    string? adoptionScript;
    readonly Dictionary<string, string> adoptedBinaries = new(StringComparer.OrdinalIgnoreCase);
    /// <summary>Executable of each client process (by pid): it never changes while the process lives.</summary>
    readonly Dictionary<int, string?> clientExes = [];
    /// <summary>Since when a thread on an outdated client has been seen idle.</summary>
    readonly Dictionary<string, DateTimeOffset> clientIdleSince = [];
    readonly Dictionary<string, string> clientWaits = [];
    /// <summary>Threads moving now, and the binary each was last moved to (a move is tried once per adopted binary).</summary>
    readonly HashSet<string> clientMoving = [];
    readonly Dictionary<string, string> clientMovedTo = [];
    /// <summary>What each client executable is, for the tile header (by path).</summary>
    readonly Dictionary<string, (string Text, string Tooltip)> clientLabels = new(StringComparer.OrdinalIgnoreCase);
    /// <summary>Wake-ups of moved threads, delivered by Reframe at their time (the old client took them with it).</summary>
    Dictionary<string, Wakeup> carriedWakeups => carried ??= CarriedWakeups.Load(CarriedFile);
    Dictionary<string, Wakeup>? carried;
    static string CarriedFile => Path.Combine(App.ProfileDir, CarriedWakeups.FileName);
    readonly HashSet<string> deliveringWakeups = [];
    bool clientGcDue;
    bool clientGcRunning;

    /// <summary>The Claude client a running Windows Claude or ChatGPT thread runs, for its tile header ("Claude 2.1.336 ·
    /// tweakcc 2.9.44 · prompts cc50afbbe"), and whether it is older than the adopted one; null when unknown.</summary>
    public (string Text, string Tooltip, bool Outdated)? ClientOf(string sessionId)
    {
        if (!State.Sessions.TryGetValue(sessionId, out var record) || record.Launch.Provider == "gemini" || WslPaths.Parse(record.Cwd, WslShare) is not null) return null;
        if (!HostSessions.TryGetValue(sessionId, out var hosted) || hosted.Pid <= 0) return null;
        if (!clientExes.TryGetValue(hosted.Pid, out var exe)) clientExes[hosted.Pid] = exe = ExecutableOf(hosted.Pid);
        if (exe is null || !string.Equals(Path.GetFileName(exe), "claude.exe", StringComparison.OrdinalIgnoreCase)) return null;
        if (!clientLabels.TryGetValue(exe, out var label)) clientLabels[exe] = label = DescribeClient(exe);
        ReadAdoption();
        var target = adoptedBinaries.GetValueOrDefault(record.Launch.Provider ?? "chatgpt");
        var outdated = target is not null && !string.Equals(exe, target, StringComparison.OrdinalIgnoreCase) && OutdatedClient(sessionId, record, ignoreTried: true) is not null;
        var tooltip = outdated
            ? $"{label.Tooltip}\nOutdated: Claude {adoptedVersion} is adopted; this thread moves to it once it has been idle a while."
            : label.Tooltip;
        return (label.Text, tooltip, outdated);
    }

    /// <summary>"Claude 2.1.336 · tweakcc 2.9.44 · prompts cc50afbbe" from the pipeline's release folder of that build (found by
    /// the executable's sha256 prefix in its folder name), else "Claude 2.1.336" from the client folder alone.</summary>
    (string Text, string Tooltip) DescribeClient(string exe)
    {
        var folder = Path.GetFileName(Path.GetDirectoryName(exe)) ?? "";
        var dash = folder.LastIndexOf('-');
        var version = dash > 0 ? folder[..dash] : null;
        var sha12 = dash > 0 ? folder[(dash + 1)..] : null;
        if (version is null || sha12 is not { Length: 12 }) return ($"Claude {(folder.Length > 0 ? folder : "?")}", exe);
        try
        {
            var releases = adoptionFile is { Length: > 0 } && File.Exists(adoptionFile)
                && JsonNode.Parse(File.ReadAllText(adoptionFile).TrimStart('\uFEFF'))?["sourceRelease"] is JsonValue source && (string?)source is { Length: > 0 } release
                ? Path.GetDirectoryName(release) : null;
            if (releases is not null && Directory.Exists(releases))
                foreach (var dir in Directory.EnumerateDirectories(releases, version + "-*"))
                {
                    var candidate = Path.Combine(dir, "candidate.json");
                    if (!File.Exists(candidate)) continue;
                    if ((string?)JsonNode.Parse(File.ReadAllText(candidate))?["candidateSha256"] is not { } sha || !sha.StartsWith(sha12, StringComparison.OrdinalIgnoreCase)) continue;
                    var name = Path.GetFileName(dir);
                    var parts = new List<string> { $"Claude {version}" };
                    foreach (var part in name[(version.Length + 1)..].Split('-'))
                        if (part.StartsWith("tweak", StringComparison.Ordinal)) parts.Add("tweakcc " + part[5..]);
                        else if (part.StartsWith("lcc", StringComparison.Ordinal)) parts.Add("prompts " + part[1..]);
                    return (string.Join(" · ", parts), $"Claude client {name}\n{exe}");
                }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Text.Json.JsonException or ArgumentException or InvalidOperationException) { }
        return ($"Claude {version}", $"Claude client {folder}\n{exe}");
    }

    /// <summary>The thread's tile header shows its model and client again.</summary>
    void HeaderChanged(string sessionId)
    {
        foreach (var window in windows.Values) window.ModelChanged(sessionId);
    }

    /// <summary>Whether the thread is being moved to a new client (it does not run for a moment, and is not ended).</summary>
    public bool MovingClient(string sessionId) => clientMoving.Contains(sessionId);

    void TickClientUpdates(DateTimeOffset now)
    {
        if (Quitting || Fixture is not null || !Writable || Connection is not { IsOpen: true, IsObserver: false }) return;
        DeliverCarriedWakeups(now);
        TickClaudeGptDeploys(now);
        if (!ReadAdoption()) return;
        var outdated = 0;
        clientWaitsForPrompt.Clear();
        foreach (var (id, record) in State.Sessions)
        {
            if (clientMoving.Contains(id) || !Runs(id) || OutdatedClient(id, record) is not { } target)
            {
                clientIdleSince.Remove(id);
                clientWaits.Remove(id);
                continue;
            }
            outdated++;
            var waits = ClientMoveWaitsFor(id, record, now);
            if (waits is not null && ClientMoveWaitsFor(id, record, now, promptAside: true) is null) clientWaitsForPrompt.Add(id);
            // What holds the move back, logged when it changes: "busy", "background", "user typing", ...
            if (clientWaits.GetValueOrDefault(id) != (waits ?? "idle"))
            {
                clientWaits[id] = waits ?? "idle";
                Trace.WriteLine($"clients: {id} on {ClientLabel(clientExes.GetValueOrDefault(HostSessions[id].Pid))} {(waits is null ? "is quiet; moves to " + ClientLabel(target) + " after " + ClientMoveIdle.TotalSeconds + " s" : "waits: " + waits)}");
            }
            if (waits is not null)
            {
                clientIdleSince.Remove(id);
                continue;
            }
            if (!clientIdleSince.TryGetValue(id, out var since)) clientIdleSince[id] = since = now;
            if (now - since < ClientMoveIdle) continue;
            clientIdleSince.Remove(id);
            _ = MoveClientAsync(id, target);
        }
        foreach (var pid in clientExes.Keys.Where(p => !HostSessions.Values.Any(h => h.Pid == p)).ToList()) clientExes.Remove(pid);
        if (outdated == 0 && clientMoving.Count == 0 && clientGcDue && !clientGcRunning) _ = CollectOldClientsAsync();
    }

    /// <summary>Reads client-adoption.json again when it changed; false without a usable record.</summary>
    bool ReadAdoption()
    {
        adoptionFile ??= Environment.GetEnvironmentVariable("REFRAME_CLIENT_ADOPTION");
        if (string.IsNullOrEmpty(adoptionFile)) return false;
        try
        {
            var written = File.GetLastWriteTimeUtc(adoptionFile);
            if (written == adoptionWritten) return adoptedBinaries.Count > 0;
            var root = JsonNode.Parse(File.ReadAllText(adoptionFile).TrimStart('\uFEFF'));
            if ((string?)root?["schema"] != "reframe.client-adoption.v1" || root["clients"] is not JsonObject clients) return false;
            adoptedBinaries.Clear();
            foreach (var (provider, node) in clients)
                if ((string?)node?["binary"] is { Length: > 0 } binary) adoptedBinaries[provider] = Path.GetFullPath(binary);
            var before = adoptedVersion;
            var beforeSha = adoptedSha;
            adoptedVersion = (string?)root["version"];
            adoptedSha = (string?)root["sha256"];
            adoptionScript = (string?)root["adoptedBy"];
            adoptionWritten = written;
            // A rebuild of the same version (another executable) is a new client too.
            var changed = before != adoptedVersion || beforeSha != adoptedSha;
            if (before is not null && changed)
                Trace.WriteLine($"clients: client {adoptedVersion} ({adoptedSha?[..Math.Min(12, adoptedSha.Length)]}) adopted (was {before}); running threads move to it when idle");
            // The tile headers show which threads are now on an older client.
            if (changed) foreach (var id in State.Sessions.Keys) HeaderChanged(id);
            return adoptedBinaries.Count > 0;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Text.Json.JsonException or ArgumentException or NotSupportedException)
        {
            return false;
        }
    }

    /// <summary>The adopted binary a Windows Claude or ChatGPT thread should run, when it runs another one; null when it
    /// is current, is a Gemini or WSL thread, or its executable cannot be read.</summary>
    string? OutdatedClient(string id, SessionRecord record, bool ignoreTried = false)
    {
        if (record.Launch.Provider == "gemini" || WslPaths.Parse(record.Cwd, WslShare) is not null) return null;
        if (!adoptedBinaries.TryGetValue(record.Launch.Provider ?? "chatgpt", out var target)) return null;
        if (!HostSessions.TryGetValue(id, out var hosted) || hosted.Pid <= 0) return null;
        if (!clientExes.TryGetValue(hosted.Pid, out var exe)) clientExes[hosted.Pid] = exe = ExecutableOf(hosted.Pid);
        if (exe is null || string.Equals(exe, target, StringComparison.OrdinalIgnoreCase)) return null;
        // Only a client Reframe adopted (one under clients\): a thread on a client of the user's choosing stays on it.
        var clientsRoot = Path.GetDirectoryName(Path.GetDirectoryName(Path.GetDirectoryName(target)));
        if (clientsRoot is null || !exe.StartsWith(clientsRoot + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase)) return null;
        // Moved to it once and still not on it (the host started another client): not again.
        return !ignoreTried && clientMovedTo.GetValueOrDefault(id) is { } tried && string.Equals(tried, target, StringComparison.OrdinalIgnoreCase) ? null : target;
    }

    /// <summary>The threads whose move to a new client waits only for a prompt that holds something or is not known: its screen decides
    /// (<see cref="CheckHeldPrompts"/>).</summary>
    readonly HashSet<string> clientWaitsForPrompt = [];

    /// <summary>What keeps restarting the thread from going unnoticed now (see the class summary); null when nothing.</summary>
    string? ClientMoveWaitsFor(string id, SessionRecord record, DateTimeOffset now, bool promptAside = false) =>
        InUse(id, record, promptAside) is { } use ? use
        : WakeupOf(id) is { } wake && wake.At - now < ClientMoveBeforeWake ? "its wake-up is due"
        : InputGuard.LastUserKey(id) is { } key && now - key < ClientMoveAfterKeys
            || chatSentAt.TryGetValue(id, out var chat) && now - chat < ClientMoveAfterKeys ? "the user writes in it"
        : taskActive.ContainsKey(id) || ScheduledTasks.IsRunThread(record, tasks) ? "a task run"
        : null;

    async Task MoveClientAsync(string id, string target)
    {
        if (!HostSessions.TryGetValue(id, out var hosted) || !State.Windows.Any(w => LayoutActions.WindowHasSession(w, id))) return;
        var from = clientExes.GetValueOrDefault(hosted.Pid);
        clientMovedTo[id] = target;
        Trace.WriteLine($"clients: moving {id} from {ClientLabel(from)} to {ClientLabel(target)}");
        if (await RestartAsync(id, "clients", ClientLabel(target)))
            clientGcDue = true;
    }

    /// <summary>Ends a running thread's client and resumes its conversation in a new one, in the same window (a move to
    /// another client; a Gemini thread's new model). A wake-up it had is carried over. True when it runs again.</summary>
    async Task<bool> RestartAsync(string id, string log, string onto)
    {
        if (!State.Sessions.TryGetValue(id, out var record) || !HostSessions.TryGetValue(id, out var hosted)) return false;
        if (State.Windows.FirstOrDefault(w => LayoutActions.WindowHasSession(w, id)) is not { } window) return false;
        var wake = WakeupOf(id);
        clientMoving.Add(id);
        var earlier = CarriedWakeups.Replacing(carriedWakeups, id, wake);
        var again = false;
        try
        {
            HostSessions.Remove(id);
            EndInHost(id, hosted);
            HostStatus.Remove(id);
            HeaderChanged(id);
            // Resumed only once its old client has exited: until then the conversation runs elsewhere.
            if (!await ExitedAsync(hosted.Pid, TimeSpan.FromSeconds(15)))
                Trace.WriteLine($"{log}: {id}: its old client (pid {hosted.Pid}) did not exit in 15 s; resuming anyway");
            if (Quitting || !State.Sessions.ContainsKey(id)) return false;
            record.Lifecycle = "open";
            if (!await StartedAgainAsync(id, window.Id))
            {
                Trace.WriteLine($"{log}: {id} did not start again on {onto}: {startErrors.GetValueOrDefault(id) ?? "unknown"}");
                return false;
            }
            again = true;
            Trace.WriteLine($"{log}: {id} runs on {onto}");
            if (wake is not null) Trace.WriteLine($"{log}: {id}: its wake-up at {wake.At.ToLocalTime():HH:mm:ss} carried over; Reframe delivers it");
            return true;
        }
        catch (Exception e)
        {
            Trace.WriteLine($"{log}: restarting {id} failed: {e.Message}");
            return false;
        }
        finally
        {
            CarriedWakeups.Replaced(carriedWakeups, id, wake, earlier, again, Quitting);
            clientMoving.Remove(id);
            SessionChanged(id);
        }
    }

    /// <summary>The threads whose new process the host was asked for, until it says whether that runs.</summary>
    readonly Dictionary<string, TaskCompletionSource<bool>> spawnWaits = [];

    void Spawned(string id, bool runs)
    {
        if (spawnWaits.Remove(id, out var wait)) wait.TrySetResult(runs);
    }

    /// <summary>Resumes a thread whose client was ended, and waits for its new process: that the host was asked for one is not it.</summary>
    async Task<bool> StartedAgainAsync(string id, string windowId)
    {
        var wait = AwaitSpawn(id);
        try
        {
            await StartOrTakeOverAsync(id, "resume", windowId);
            if (!HostSessions.TryGetValue(id, out var asked)) return false;
            if (asked.Pid <= 0) await System.Threading.Tasks.Task.WhenAny(wait.Task, System.Threading.Tasks.Task.Delay(TimeSpan.FromSeconds(30)));
            return HostSessions.TryGetValue(id, out var hosted) && hosted.Instance == asked.Instance && hosted.Pid > 0;
        }
        finally
        {
            if (spawnWaits.GetValueOrDefault(id) == wait) spawnWaits.Remove(id);
        }
    }

    /// <summary>Types a carried wake-up's prompt into its thread once its time (and a grace) passed, the thread is idle,
    /// and nothing ran in it since that time (the new client may keep wake-ups after all, or the user went on).</summary>
    void DeliverCarriedWakeups(DateTimeOffset now)
    {
        foreach (var (id, wake) in carriedWakeups.ToList())
        {
            // Its client is being replaced: neither given nor dropped before that has ended.
            if (clientMoving.Contains(id)) continue;
            if (!State.Sessions.TryGetValue(id, out var record))
            {
                carriedWakeups.Remove(id);
                continue;
            }
            if (now < wake.At + CarriedWakeGrace || !Runs(id) || StatusOf(id) != "idle" || !deliveringWakeups.Add(id)) continue;
            _ = DeliverCarriedWakeupAsync(id, record.ClaudeSessionId, wake);
        }
    }

    async Task DeliverCarriedWakeupAsync(string id, string claudeSessionId, Wakeup wake)
    {
        try
        {
            var last = await System.Threading.Tasks.Task.Run(() => FindTranscript(claudeSessionId) is { } file ? Wakeups.LastEntryAt(file) : null);
            // Kept for the next start with the others, or until its client is replaced.
            if (Quitting || clientMoving.Contains(id) || carriedWakeups.GetValueOrDefault(id) != wake) return;
            carriedWakeups.Remove(id);
            if (last is { } at && at >= wake.At - TimeSpan.FromSeconds(5))
            {
                Trace.WriteLine($"clients: {id}: carried wake-up not delivered; the thread ran at {at.ToLocalTime():HH:mm:ss}, after its time");
                return;
            }
            Trace.WriteLine($"clients: {id}: delivering its carried wake-up of {wake.At.ToLocalTime():HH:mm:ss}");
            await TypeIntoAsync(id, Wakeups.CarriedPrompt(wake));
        }
        catch (Exception e)
        {
            Trace.WriteLine($"clients: {id}: carried wake-up failed: {e.Message}");
        }
        finally
        {
            deliveringWakeups.Remove(id);
        }
    }

    static async Task<bool> ExitedAsync(int pid, TimeSpan limit)
    {
        try
        {
            using var process = Process.GetProcessById(pid);
            using var cancel = new CancellationTokenSource(limit);
            await process.WaitForExitAsync(cancel.Token);
            return true;
        }
        catch (ArgumentException) { return true; }
        catch (OperationCanceledException) { return false; }
        catch (InvalidOperationException) { return true; }
    }

    /// <summary>"2.1.336-c406617f3cc1" for a client folder's executable.</summary>
    static string ClientLabel(string? exe) => exe is null ? "an unknown client" : Path.GetFileName(Path.GetDirectoryName(exe)) ?? exe;

    /// <summary>The adopt-client.ps1 that wrote the adoption, or, once that release's maintenance folder is pruned, the
    /// newest one beside it; null when none is there.</summary>
    string? AdoptionScript()
    {
        if (adoptionScript is not { Length: > 0 } script) return null;
        if (File.Exists(script)) return script;
        try
        {
            var root = Path.GetDirectoryName(Path.GetDirectoryName(script));
            if (root is null || !Directory.Exists(root)) return null;
            return Directory.EnumerateDirectories(root).Select(d => Path.Combine(d, "adopt-client.ps1")).Where(File.Exists)
                .OrderByDescending(f => File.GetLastWriteTimeUtc(f)).FirstOrDefault();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or ArgumentException)
        {
            return null;
        }
    }

    /// <summary>adopt-client.ps1 -GcOnly, hidden and off the UI thread, after the threads moved off the old clients.</summary>
    async Task CollectOldClientsAsync()
    {
        clientGcDue = false;
        if (AdoptionScript() is not { } script)
        {
            Trace.WriteLine("clients: no adopt-client.ps1 found to collect old client folders");
            return;
        }
        clientGcRunning = true;
        try
        {
            var (exit, output) = await RunHiddenPwshAsync(script, ["-GcOnly"], TimeSpan.FromMinutes(2));
            Trace.WriteLine(exit == 0 ? "clients: old client folders collected (client-gc.json)" : $"clients: collecting old client folders failed ({exit}): {Tail(output)}");
        }
        finally
        {
            clientGcRunning = false;
        }
    }

    static string? ExecutableOf(int pid)
    {
        var handle = OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, false, pid);
        if (handle == IntPtr.Zero) return null;
        try
        {
            var buffer = new char[1024];
            var size = buffer.Length;
            return QueryFullProcessImageName(handle, 0, buffer, ref size) ? Path.GetFullPath(new string(buffer, 0, size)) : null;
        }
        finally
        {
            CloseHandle(handle);
        }
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool QueryFullProcessImageName(IntPtr process, int flags, char[] name, ref int size);

    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);
}
