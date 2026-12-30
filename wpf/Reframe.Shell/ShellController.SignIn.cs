using System.Diagnostics;
using System.IO;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Unified sign-in state for ChatGPT, Claude and Gemini, on-demand sign-in actions, and detection of
/// <c>/login</c> typed in a ChatGPT thread while ChatGPT is signed out.</summary>
sealed partial class ShellController
{
    readonly SignInHold claudeSignInHold = new();
    readonly SignInHold geminiSignInHold = new();
    bool claudeSigningIn, geminiSigningIn, geminiChecking;
    DateTimeOffset geminiSignInCheckedAt;
    static readonly TimeSpan GeminiRecheckEvery = TimeSpan.FromMinutes(1);

    FileSystemWatcher? loginHistoryWatcher;
    long loginHistoryOffset;
    bool loginHistoryReading, loginHistoryAgain;
    DispatcherTimer? signInHoldExpiryTimer;

    public ProviderSignInState ChatGptSignInState =>
        ProviderSignIn.ChatGpt(ProxyState, ProxySignedIn, ProxyBusy, ProxyControllable, signInHold.Holds(DateTimeOffset.Now));

    public ProviderSignInState SignInStateOf(string? provider) => provider switch
    {
        "anthropic" => ProviderSignIn.Simple("anthropic", claudeSignInHold.Holds(DateTimeOffset.Now) ? false : null, claudeSigningIn, Writable && ClaudeExe is not null),
        "gemini" => ProviderSignIn.Simple("gemini", geminiSignInHold.Holds(DateTimeOffset.Now) ? false : null, geminiSigningIn, Writable && AgyExe is not null),
        "chatgpt" => ChatGptSignInState,
        _ => new ProviderSignInState(provider ?? "", SignInKind.Unknown, false),
    };

    string? ClaudeExe =>
        Environment.GetEnvironmentVariable("REFRAME_ANTHROPIC_CLAUDE_BIN") is { Length: > 0 } pinned && File.Exists(pinned)
            ? pinned
            : Settings.FindClaude(null, Environment.GetEnvironmentVariable("PATH"), Environment.GetEnvironmentVariable("PATHEXT"));

    string? AgyExe => ModelCatalog.FindAgy(Environment.GetEnvironmentVariable, File.Exists);

    public void ActOnSignIn(string provider)
    {
        switch (provider)
        {
            case "chatgpt":
                if (ProxyState == Core.ProxyState.Down) _ = ProxyActionAsync("start");
                else if (ChatGptSignInState.Kind == SignInKind.SignedOut) _ = ProxySignInAsync();
                break;
            case "anthropic":
                _ = SignInClaudeAsync();
                break;
            case "gemini":
                _ = SignInGeminiAsync();
                break;
        }
    }

    async Task MaybeRecheckGeminiSignInAsync()
    {
        if (Fixture is not null || geminiSigningIn || geminiChecking) return;
        var now = DateTimeOffset.Now;
        if (!geminiSignInHold.Holds(now) || now - geminiSignInCheckedAt < GeminiRecheckEvery) return;
        await CheckGeminiSignInAsync();
    }

    async Task<bool?> CheckGeminiSignInAsync()
    {
        if (Fixture is not null || geminiSigningIn || geminiChecking || AgyExe is not { } agy) return null;
        geminiChecking = true;
        var startedAt = DateTimeOffset.Now;
        geminiSignInCheckedAt = startedAt;
        try
        {
            var now = await Task.Run(() => ProviderSignIn.CheckAgyStatus(agy, TimeSpan.FromSeconds(15)));
            if (now is not { } told) return null;
            var checkNow = DateTimeOffset.Now;
            var wasHolding = geminiSignInHold.Holds(checkNow);
            var wasConfirmed = geminiSignInHold.Confirmed;
            geminiSignInHold.Checked(told, checkNow, startedAt);
            ScheduleSignInHoldExpiry();
            if (geminiSignInHold.Holds(checkNow) != wasHolding || geminiSignInHold.Confirmed != wasConfirmed)
            {
                Trace.WriteLine($"signin: Gemini {(told ? "signed in" : "signed out")}");
                WriteThreadMap();
                ProxyChanged?.Invoke();
            }
            return told;
        }
        finally
        {
            geminiChecking = false;
        }
    }

    async Task SignInClaudeAsync()
    {
        if (claudeSigningIn || !Writable || ClaudeExe is not { } exe) return;
        claudeSigningIn = true;
        ProxyChanged?.Invoke();
        int? exitCode = null;
        try
        {
            exitCode = await RunCliLoginAsync(exe, "auth login --claudeai", "Claude");
        }
        finally
        {
            claudeSigningIn = false;
            claudeSignInHold.LoginFinished(exitCode, exitCode == 0 ? true : null, DateTimeOffset.Now);
            WriteThreadMap();
            ProxyChanged?.Invoke();
        }
        if (exitCode != 0)
            toasts?.Show("", "Claude not signed in", "Claude sign-in did not finish. Try the Claude button at the top right again, or run /login in a Claude thread.");
    }

    async Task SignInGeminiAsync()
    {
        if (geminiSigningIn || !Writable || AgyExe is not { } exe) return;
        geminiSigningIn = true;
        ProxyChanged?.Invoke();
        int? exitCode = null;
        bool? fresh = null;
        try
        {
            exitCode = await RunCliLoginAsync(exe, "login", "Gemini");
        }
        finally
        {
            geminiSigningIn = false;
            if (exitCode == 0)
            {
                var checkStartedAt = DateTimeOffset.Now;
                geminiSignInCheckedAt = checkStartedAt;
                fresh = await Task.Run(() => ProviderSignIn.CheckAgyStatus(exe, TimeSpan.FromSeconds(15)));
                geminiSignInHold.LoginFinished(exitCode, fresh, DateTimeOffset.Now, checkStartedAt);
            }
            ScheduleSignInHoldExpiry();
            WriteThreadMap();
            ProxyChanged?.Invoke();
        }
        if (exitCode != 0 || fresh != true || geminiSignInHold.Holds(DateTimeOffset.Now))
            toasts?.Show("", "Gemini not signed in", "Gemini sign-in did not finish. Try the Gemini button at the top right again, or run agy login in a terminal.");
    }

    static async Task<int?> RunCliLoginAsync(string exe, string args, string label)
    {
        Process? login = null;
        try
        {
            login = Process.Start(new ProcessStartInfo(exe, args)
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true, RedirectStandardInput = true,
                WorkingDirectory = Path.GetDirectoryName(exe) ?? Environment.CurrentDirectory,
            });
            if (login is not null)
            {
                _ = login.StandardOutput.ReadToEndAsync();
                _ = login.StandardError.ReadToEndAsync();
                await login.WaitForExitAsync().WaitAsync(TimeSpan.FromMinutes(15));
                return login.ExitCode;
            }
        }
        catch (TimeoutException)
        {
            Trace.WriteLine($"signin: {label} sign-in not finished within 15 minutes; stopped");
            try { login?.Kill(entireProcessTree: true); } catch (InvalidOperationException) { }
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or IOException)
        {
            Trace.WriteLine($"signin: {label} sign-in did not run: {e.Message}");
        }
        finally
        {
            login?.Dispose();
        }
        return null;
    }

    // ---------- L7: /login typed in a ChatGPT thread while ChatGPT is signed out ----------

    void SyncLoginWatch()
    {
        if (Fixture is not null) return;
        var shouldWatch = ChatGptSignInState.Kind == SignInKind.SignedOut;
        if (shouldWatch && loginHistoryWatcher is null) StartLoginWatch();
        else if (!shouldWatch && loginHistoryWatcher is not null) StopLoginWatch();
    }

    void StartLoginWatch()
    {
        var dir = ClaudeRegistry.Home();
        if (!Directory.Exists(dir)) return;
        var file = Path.Combine(dir, PromptHistory.FileName);
        loginHistoryOffset = File.Exists(file) ? new FileInfo(file).Length : 0;
        try
        {
            var watcher = new FileSystemWatcher(dir, PromptHistory.FileName) { NotifyFilter = NotifyFilters.LastWrite | NotifyFilters.Size };
            watcher.Changed += (_, _) => Ui.InvokeAsync(() => _ = ReadLoginHistoryAsync(file));
            watcher.EnableRaisingEvents = true;
            loginHistoryWatcher = watcher;
        }
        catch (Exception e) when (e is IOException or ArgumentException or UnauthorizedAccessException)
        {
        }
    }

    void StopLoginWatch()
    {
        loginHistoryWatcher?.Dispose();
        loginHistoryWatcher = null;
    }

    void StopSignInHoldExpiry()
    {
        signInHoldExpiryTimer?.Stop();
        signInHoldExpiryTimer = null;
    }

    /// <summary>Sets a single one-shot timer for the earliest temporary sign-in hold expiry (ChatGPT or Gemini), so the
    /// UI redraws and the /login watcher stops as soon as the hold runs out.</summary>
    void ScheduleSignInHoldExpiry()
    {
        StopSignInHoldExpiry();
        if (Fixture is not null) return;
        var now = DateTimeOffset.Now;
        if (SignInHold.NextExpiry(now, signInHold, geminiSignInHold) is not { } at) return;
        var delay = at - now;
        if (delay < TimeSpan.FromMilliseconds(50)) delay = TimeSpan.FromMilliseconds(50);
        var timer = new DispatcherTimer { Interval = delay };
        timer.Tick += (_, _) =>
        {
            timer.Stop();
            if (ReferenceEquals(signInHoldExpiryTimer, timer)) signInHoldExpiryTimer = null;
            var tickNow = DateTimeOffset.Now;
            var changed = signInHold.Expire(tickNow) | geminiSignInHold.Expire(tickNow);
            if (changed)
            {
                WriteThreadMap();
                SyncLoginWatch();
                ProxyChanged?.Invoke();
            }
            ScheduleSignInHoldExpiry();
        };
        signInHoldExpiryTimer = timer;
        timer.Start();
    }

    /// <summary>Runs on the UI thread (single owner of <see cref="loginHistoryOffset"/> and <see cref="State"/>),
    /// while the file read itself runs off the UI thread.</summary>
    async Task ReadLoginHistoryAsync(string file)
    {
        if (loginHistoryReading)
        {
            loginHistoryAgain = true;
            return;
        }
        loginHistoryReading = true;
        try
        {
            do
            {
                loginHistoryAgain = false;
                if (ChatGptSignInState.Kind != SignInKind.SignedOut) return;
                var startOffset = loginHistoryOffset;
                (IReadOnlyList<string> Sessions, long NextOffset) result;
                try
                {
                    result = await Task.Run(() => ProviderSignIn.ReadLoginHistory(file, startOffset));
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    return;
                }
                loginHistoryOffset = result.NextOffset;
                foreach (var sessionId in result.Sessions)
                {
                    var isChatGpt = State.Sessions.Values.Any(r => (r.Launch.Provider ?? "chatgpt") == "chatgpt" && r.ClaudeSessionId == sessionId);
                    if (!isChatGpt) continue;
                    Trace.WriteLine($"signin: /login typed in ChatGPT thread {sessionId} while ChatGPT is signed out");
                    toasts?.Show(ProviderSignIn.SignInToastAction, "Wrong sign-in for ChatGPT",
                        "/login signs in to Anthropic, not ChatGPT. Click here or the ChatGPT button at the top right to sign in.");
                    break;
                }
            }
            while (loginHistoryAgain);
        }
        finally
        {
            loginHistoryReading = false;
        }
    }
}
