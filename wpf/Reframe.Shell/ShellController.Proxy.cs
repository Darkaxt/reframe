using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Watches the local proxy the ChatGPT threads talk to (<see cref="ProxyWatch"/>): a check every half minute,
/// shown at the foot of the session list, and a toast when it goes down or comes back while a ChatGPT thread runs.
/// Stop, start and restart go through the proxy's own supervisor only (<see cref="ProxyControl"/>).</summary>
sealed partial class ShellController
{
    static readonly TimeSpan ProxyEvery = TimeSpan.FromSeconds(30);
    static readonly HttpClient ProxyClient = new() { Timeout = TimeSpan.FromSeconds(3) };

    readonly ProxyWatch proxy = new();
    DispatcherTimer? proxyTimer;
    string? proxyAt;
    DateTimeOffset? proxyCheckedAt;

    public event Action? ProxyChanged;

    ProxyInstall? proxyInstall;
    string? proxyBusy;

    /// <summary>What the proxy buttons are doing now ("Restarting…"), or null.</summary>
    public string? ProxyBusy => proxyBusy;
    /// <summary>Whether Reframe can stop and start the proxy (its supervisor and launcher are installed).</summary>
    public bool ProxyControllable => proxyInstall is not null && Writable;
    /// <summary>How many ChatGPT threads run now (they lose their model while the proxy is down).</summary>
    public int ChatGptRunning => State.Sessions.Values.Count(r => (r.Launch.Provider ?? "chatgpt") == "chatgpt" && Runs(r.Id));

    public ProxyState ProxyState => proxy.State;
    /// <summary>The health address of the last check, probed again while the settings file cannot be read.</summary>
    Uri? proxyHealth;

    /// <summary>Whether what goes into ChatGPT threads waits: the checks watch a proxy (the settings named one at the last
    /// check that could read them) and none has seen it answer since it last failed (from Reframe's start too), or its sign-in
    /// is lost.</summary>
    bool ProxyHolds => Fixture is null && proxyAt is not null && (proxy.State != Core.ProxyState.Up || signInHold.Holds(DateTimeOffset.Now));
    public string? ProxyAddress => proxyAt;
    public DateTimeOffset? ProxyCheckedAt => proxyCheckedAt;

    void StartProxyWatch()
    {
        if (Fixture is not null) return;
        proxyInstall = ProxyControl.Find(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));
        proxyTimer = new DispatcherTimer { Interval = ProxyEvery };
        proxyTimer.Tick += async (_, _) => await CheckProxyAsync();
        proxyTimer.Start();
        _ = CheckProxyAsync();
    }

    void StopProxyWatch()
    {
        proxyTimer?.Stop();
        proxyTimer = null;
        StopLoginWatch();
        StopSignInHoldExpiry();
    }

    static Uri? ProxyUrl() => ProxyUrl(out _);

    /// <summary>The proxy's health address from the Claude settings; <paramref name="unread"/> when the file could not be
    /// read or is not a JSON object just now (being written), which says nothing about the proxy.</summary>
    static Uri? ProxyUrl(out bool unread)
    {
        unread = false;
        string text;
        try
        {
            text = File.ReadAllText(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".claude", "settings.json"));
        }
        catch (FileNotFoundException)
        {
            return null;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            unread = true;
            return null;
        }
        if (ProxyWatch.HealthUrl(text) is { } url) return url;
        try
        {
            unread = System.Text.Json.Nodes.JsonNode.Parse(text) is not System.Text.Json.Nodes.JsonObject;
        }
        catch (System.Text.Json.JsonException)
        {
            unread = true;
        }
        return null;
    }

    static async Task<bool> ProbeProxyAsync(Uri url)
    {
        try
        {
            using var response = await ProxyClient.GetAsync(url);
            return response.IsSuccessStatusCode;
        }
        catch (Exception e) when (e is HttpRequestException or TaskCanceledException)
        {
            return false;
        }
    }

    /// <summary>"stop", "start" or "restart", through the proxy's own supervisor only; a proxy it does not run is left
    /// alone. Says how it went in a toast and in main.log.</summary>
    public async Task ProxyActionAsync(string action)
    {
        if (proxyInstall is not { } install || proxyBusy is not null || !Writable) return;
        proxyBusy = action switch { "stop" => "Stopping…", "start" => "Starting…", _ => "Restarting…" };
        ProxyChanged?.Invoke();
        string? failure = null;
        try
        {
            if (action is "stop" or "restart")
            {
                failure = await Task.Run(() => ProxyControl.Stop(ProxyControl.Instance, TimeSpan.FromSeconds(15))) switch
                {
                    ProxyStop.NotRunning => "No supervisor runs this proxy (it was started by hand), so Reframe left it alone.",
                    ProxyStop.TimedOut => "The proxy did not stop within 15 seconds; nothing else was touched.",
                    _ => null,
                };
                if (failure is null && action == "stop")
                {
                    proxy.Observe(false);
                    proxy.Observe(false);
                    proxyCheckedAt = DateTimeOffset.Now;
                }
            }
            if (failure is null && action is "start" or "restart")
            {
                var skill = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".claude", "skills", "approach-recovery-ledger", "SKILL.md");
                failure = ProxyControl.Start(install, Path.Combine(App.ProfileDir, "proxy-scratch"), skill);
                if (failure is null)
                {
                    var url = ProxyUrl();
                    var up = false;
                    for (var i = 0; i < 30 && url is not null && !(up = await ProbeProxyAsync(url)); i++) await Task.Delay(1000);
                    if (up)
                    {
                        proxy.Observe(true);
                        proxyCheckedAt = DateTimeOffset.Now;
                    }
                    else failure = "The proxy did not answer within 30 seconds of starting.";
                }
            }
        }
        finally
        {
            proxyBusy = null;
            ProxyChanged?.Invoke();
        }
        var done = action switch { "stop" => "stopped", "start" => "started", _ => "restarted" };
        Trace.WriteLine($"proxy: {action} {(failure is null ? "done" : "failed: " + failure)}");
        toasts?.Show("", failure is null ? $"Proxy {done}" : $"Proxy not {done}",
            failure ?? (action == "stop" ? "The ChatGPT threads cannot reach their model until it is started." : "The ChatGPT threads can reach their model."));
    }

    async Task CheckProxyAsync()
    {
        _ = MaybeRecheckGeminiSignInAsync();
        if (proxyBusy is not null) return;
        var url = ProxyUrl(out var unread);
        // An unreadable settings file keeps the proxy watched at its last address (its runs wait while it is down, and go
        // in once it answers there).
        if (url is null && unread)
        {
            if (proxyHealth is null) return;
            url = proxyHealth;
        }
        if (url is null)
        {
            // Not watched any more, whatever the state (one failed check leaves it Unknown, with its runs waiting).
            var watched = proxy.State != Core.ProxyState.Unknown || proxyAt is not null;
            proxy.Reset();
            proxyAt = null;
            proxyHealth = null;
            if (watched) ProxyChanged?.Invoke();
            return;
        }
        proxyAt = $"{url.Host}:{url.Port}";
        proxyHealth = url;
        var answered = await ProbeProxyAsync(url);
        if (proxyBusy is not null) return;
        proxyCheckedAt = DateTimeOffset.Now;
        var change = proxy.Observe(answered);
        if (proxy.State == Core.ProxyState.Up && (change != ProxyChange.None || DateTimeOffset.Now - signInCheckedAt > (signInHold.Holds(DateTimeOffset.Now) ? ProxyEvery / 2 : SignInEvery))) await CheckSignInAsync();
        if (change == ProxyChange.None) return;
        Trace.WriteLine($"proxy: {proxyAt} {(change == ProxyChange.Down ? "is not answering" : change == ProxyChange.Recovered ? "answers again" : "answers")}");
        SyncLoginWatch();
        ProxyChanged?.Invoke();
        if (change == ProxyChange.Display || ChatGptRunning == 0) return;
        if (change == ProxyChange.Down) toasts?.Show(ProviderSignIn.ProxyStartToastAction, "Proxy not answering", "The ChatGPT threads cannot reach their model until it is back. Click here or the ChatGPT button at the top right to start it.");
        else toasts?.Show("", "Proxy is back", "The ChatGPT threads can reach their model again.");
    }

    // ---------- the proxy's ChatGPT sign-in ----------

    static readonly TimeSpan SignInEvery = TimeSpan.FromMinutes(5);
    DateTimeOffset signInCheckedAt;
    bool? signedIn;

    /// <summary>Whether the proxy is signed in to ChatGPT (its <c>codex auth status</c>), null while not known. /healthz
    /// answers either way; a signed-out proxy answers every request with 401.</summary>
    public bool? ProxySignedIn => signedIn;

    string? ProxyExe => proxyInstall is { } install && Path.Combine(install.Directory, "claude-code-proxy.exe") is var exe && File.Exists(exe) ? exe : null;

    /// <summary>Runs the proxy's <c>codex auth status</c> (no window, local only: no request is sent to the model); a
    /// change is shown in the proxy row, and a sign-out is told in a toast while ChatGPT threads are there. Returns
    /// this check's own answer (null when it could not tell), never the cached value.</summary>
    async Task<bool?> CheckSignInAsync()
    {
        var startedAt = DateTimeOffset.Now;
        signInCheckedAt = startedAt;
        if (ProxyExe is not { } exe) return null;
        var now = await Task.Run(() => ProxySignIn.Status(exe, TimeSpan.FromSeconds(20)));
        if (now is { } told)
        {
            var wasHeld = signInHold.Holds(DateTimeOffset.Now);
            signInHold.Checked(told, DateTimeOffset.Now, startedAt);
            ScheduleSignInHoldExpiry();
            if (signInHold.Holds(DateTimeOffset.Now) != wasHeld)
            {
                WriteThreadMap();
                SyncLoginWatch();
                ProxyChanged?.Invoke();
            }
        }
        if (now is null || now == signedIn) return now;
        var was = signedIn;
        signedIn = now;
        Trace.WriteLine($"proxy: ChatGPT {(now == true ? "signed in" : "signed out")}");
        WriteThreadMap();
        SyncLoginWatch();
        ProxyChanged?.Invoke();
        if (now == false && State.Sessions.Values.Any(r => (r.Launch.Provider ?? "chatgpt") == "chatgpt"))
            toasts?.Show(ProviderSignIn.SignInToastAction, "ChatGPT signed out", "The proxy's ChatGPT sign-in has expired, so ChatGPT threads get no answers. Click here or the ChatGPT button at the top right to sign in.");
        else if (now == true && was == false)
            toasts?.Show("", "ChatGPT signed in", "The ChatGPT threads can reach their model again; send the last message again where one failed.");
        return now;
    }

    /// <summary>The proxy row's Sign in: the proxy's own <c>codex auth login</c>, without a window. It prints the
    /// authorization address and waits for the browser's callback on localhost; Reframe opens that address in the
    /// default browser for the user to sign in, waits up to 15 minutes, then checks the status again. Its output is not
    /// logged (the address holds the sign-in's one-time state).</summary>
    public async Task ProxySignInAsync()
    {
        if (ProxyExe is not { } exe || proxyBusy is not null || !Writable) return;
        proxyBusy = "Signing in…";
        SyncLoginWatch();
        ProxyChanged?.Invoke();
        Process? login = null;
        int? exitCode = null;
        try
        {
            login = Process.Start(new ProcessStartInfo(exe, "codex auth login")
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true, RedirectStandardInput = true,
                WorkingDirectory = Path.GetDirectoryName(exe)!,
            });
            if (login is not null)
            {
                _ = login.StandardError.ReadToEndAsync();
                var opened = false;
                var reading = Task.Run(async () =>
                {
                    while (await login.StandardOutput.ReadLineAsync() is { } line)
                        if (!opened && ProxySignIn.AuthorizeUrl(line) is { } url)
                        {
                            opened = true;
                            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true })?.Dispose();
                            Trace.WriteLine("proxy: sign-in page opened in the browser");
                        }
                });
                await login.WaitForExitAsync().WaitAsync(TimeSpan.FromMinutes(15));
                await reading;
                exitCode = login.ExitCode;
                if (!opened) Trace.WriteLine("proxy: the sign-in printed no address to open");
            }
        }
        catch (TimeoutException)
        {
            Trace.WriteLine("proxy: sign-in not finished within 15 minutes; stopped");
            try { login?.Kill(entireProcessTree: true); } catch (InvalidOperationException) { }
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or IOException)
        {
            Trace.WriteLine($"proxy: sign-in did not run: {e.Message}");
        }
        finally
        {
            login?.Dispose();
            proxyBusy = null;
        }
        bool? fresh = null;
        if (exitCode == 0)
        {
            var checkStartedAt = DateTimeOffset.Now;
            fresh = await CheckSignInAsync();
            signInHold.LoginFinished(exitCode, fresh, DateTimeOffset.Now, checkStartedAt);
        }
        ScheduleSignInHoldExpiry();
        WriteThreadMap();
        SyncLoginWatch();
        ProxyChanged?.Invoke();
        if (exitCode != 0 || fresh != true || signInHold.Holds(DateTimeOffset.Now))
            toasts?.Show(ProviderSignIn.SignInToastAction, "ChatGPT not signed in", "The proxy still says it is not signed in. Click here or the ChatGPT button at the top right to try again.");
    }
}
