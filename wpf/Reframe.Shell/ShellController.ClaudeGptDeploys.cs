using System.Diagnostics;
using System.IO;
using System.Text.Json.Nodes;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Reframe deploys what the ClaudeGPT pipeline builds and qualifies, at moments its threads would not notice:
/// - a patched Claude client the pipeline publishes as client\active.json's pendingCandidate is adopted at once
///   (adopt-client.ps1, which checks its qualification); the threads then move to it when idle (ClientUpdates);
/// - a proxy release staged in proxy-pending.json ({release, version, sha256, publishedAt}) is deployed with the
///   pipeline's deploy-release.ps1 -ProxyRelease (its health, catalogue, hash and version checks and its rollback stay
///   in the path) once no ChatGPT thread is in a turn; deferred (exit 3) it is tried again later, failed (exit 1) not
///   again for that build. Deployed, proxy-pending.json is removed.</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ProxyDeferRetry = TimeSpan.FromMinutes(5);

    static string ClaudeGptRoot =>
        Environment.GetEnvironmentVariable("REFRAME_CLAUDEGPT_MAINTENANCE") is { Length: > 0 } root ? root : @"D:\Tools\claudegpt-maintenance";

    DateTime? candidatesWritten;
    bool adoptingClient;
    /// <summary>The proxy build last deployed or failed (its sha256), not tried again; when a deferred one is due again.</summary>
    string? proxyReleaseDone;
    DateTimeOffset proxyReleaseRetryAt;
    bool deployingProxy;

    void TickClaudeGptDeploys(DateTimeOffset now)
    {
        // Only the installation that adopts clients (its launcher names the adoption record) deploys: a test or smoke
        // instance with a profile of its own must not touch the pipeline's client or the user's proxy.
        if (Environment.GetEnvironmentVariable("REFRAME_CLIENT_ADOPTION") is not { Length: > 0 }) return;
        TickClientCandidate();
        TickProxyRelease(now);
    }

    /// <summary>adopt-client.ps1 each time the pipeline's client\active.json changes (first seen: only when it is newer
    /// than the adoption record).</summary>
    void TickClientCandidate()
    {
        if (adoptingClient) return;
        var active = Path.Combine(ClaudeGptRoot, "client", "active.json");
        DateTime written;
        try
        {
            if (!File.Exists(active)) return;
            written = File.GetLastWriteTimeUtc(active);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { return; }
        var first = candidatesWritten is null;
        if (written == candidatesWritten) return;
        candidatesWritten = written;
        ReadAdoption();
        if (first && adoptionFile is { Length: > 0 } record && File.Exists(record) && File.GetLastWriteTimeUtc(record) >= written) return;
        if (AdoptionScript() is not { } script) return;
        _ = AdoptClientAsync(script);
    }

    async Task AdoptClientAsync(string script)
    {
        adoptingClient = true;
        try
        {
            Trace.WriteLine("claudegpt: the client pipeline changed; adopting its candidate (adopt-client.ps1)");
            var (exit, error) = await RunHiddenPwshAsync(script, [], TimeSpan.FromMinutes(10));
            Trace.WriteLine(exit == 0 ? "claudegpt: adopt-client.ps1 done" : $"claudegpt: adopt-client.ps1 failed ({exit}): {Tail(error)}");
        }
        finally
        {
            adoptingClient = false;
        }
    }

    void TickProxyRelease(DateTimeOffset now)
    {
        if (deployingProxy || now < proxyReleaseRetryAt) return;
        var pending = Path.Combine(ClaudeGptRoot, "proxy-pending.json");
        string? release, version, sha;
        try
        {
            if (!File.Exists(pending)) return;
            var node = JsonNode.Parse(File.ReadAllText(pending).TrimStart('\uFEFF'));
            release = (string?)node?["release"];
            version = (string?)node?["version"];
            sha = (string?)node?["sha256"];
            if (node?["deployedAt"] is not null) return;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Text.Json.JsonException or InvalidOperationException)
        {
            return;
        }
        if (release is not { Length: > 0 } || !Directory.Exists(release)) return;
        var key = sha ?? release;
        if (key == proxyReleaseDone) return;
        // Not while a ChatGPT thread waits on the proxy (in a turn or starting): it would lose that request.
        if (State.Sessions.Values.Any(r => r.Launch.Provider is null or "chatgpt" && Runs(r.Id) && StatusOf(r.Id) is "busy" or "starting")) return;
        var script = Path.Combine(ClaudeGptRoot, "deploy-release.ps1");
        if (!File.Exists(script)) return;
        _ = DeployProxyAsync(script, pending, release, version ?? Path.GetFileName(release), key);
    }

    async Task DeployProxyAsync(string script, string pending, string release, string version, string key)
    {
        deployingProxy = true;
        proxyBusy = "Updating…";
        ProxyChanged?.Invoke();
        try
        {
            Trace.WriteLine($"claudegpt: deploying proxy {version}");
            var (exit, error) = await RunHiddenPwshAsync(script, ["-ProxyRelease", release, "-IdleWaitMinutes", "2"], TimeSpan.FromMinutes(15));
            switch (exit)
            {
                case 0:
                    proxyReleaseDone = key;
                    Trace.WriteLine($"claudegpt: proxy {version} deployed");
                    try
                    {
                        if (File.Exists(pending) && JsonNode.Parse(File.ReadAllText(pending).TrimStart('\uFEFF')) is { } node
                            && ((string?)node["sha256"] ?? (string?)node["release"]) == key) File.Delete(pending);
                    }
                    catch (Exception e) when (e is IOException or UnauthorizedAccessException or System.Text.Json.JsonException) { }
                    toasts?.Show("", "Proxy updated", $"The ChatGPT proxy runs {version} now.");
                    break;
                case 3:
                    proxyReleaseRetryAt = DateTimeOffset.Now + ProxyDeferRetry;
                    Trace.WriteLine($"claudegpt: proxy {version} deferred (a request was active); trying again in {ProxyDeferRetry.TotalMinutes:0} min");
                    break;
                default:
                    proxyReleaseDone = key;
                    Trace.WriteLine($"claudegpt: proxy {version} not deployed ({exit}); the old proxy runs: {Tail(error)}");
                    toasts?.Show("", "Proxy update failed", $"Proxy {version} was not deployed; the previous one runs. Its receipt is in {release}.");
                    break;
            }
        }
        finally
        {
            deployingProxy = false;
            proxyBusy = null;
            ProxyChanged?.Invoke();
        }
    }

    static string Tail(string text) => text.Length > 400 ? "…" + text[^400..] : text;

    /// <summary>A PowerShell script run hidden and off the UI thread: its exit code (-1 when it did not start or ran past
    /// the limit, then ended) and its error output.</summary>
    static Task<(int Exit, string Error)> RunHiddenPwshAsync(string script, string[] arguments, TimeSpan limit) =>
        System.Threading.Tasks.Task.Run(() =>
        {
            try
            {
                var info = new ProcessStartInfo("pwsh.exe") { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
                foreach (var a in new[] { "-NoProfile", "-NonInteractive", "-File", script }.Concat(arguments)) info.ArgumentList.Add(a);
                using var process = Process.Start(info);
                if (process is null) return (-1, "not started");
                var stdout = process.StandardOutput.ReadToEndAsync();
                var stderr = process.StandardError.ReadToEndAsync();
                // Only the pwsh started here is ended: what it starts to outlive it (the proxy's supervisor, by design)
                // keeps running.
                if (!process.WaitForExit((int)limit.TotalMilliseconds))
                {
                    try { process.Kill(entireProcessTree: false); } catch (InvalidOperationException) { }
                    return (-1, "timed out");
                }
                // Its exit code is the result. A process it left running may hold the output pipes open, so their end
                // is not waited for long.
                var error = stderr.Wait(TimeSpan.FromSeconds(5)) ? stderr.Result.Trim() : "";
                return (process.ExitCode, error);
            }
            catch (Exception e) when (e is System.ComponentModel.Win32Exception or IOException or InvalidOperationException)
            {
                return (-1, e.Message);
            }
        });
}
