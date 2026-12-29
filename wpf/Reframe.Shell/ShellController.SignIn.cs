using System.Diagnostics;
using System.IO;
using System.Text;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Unified sign-in state for ChatGPT, Claude and Gemini, immediate re-check (<see cref="CheckSignInNow"/>),
/// and detection of <c>/login</c> typed in a ChatGPT thread while ChatGPT is signed out.</summary>
sealed partial class ShellController
{
    bool checkingSignInNow;
    bool? claudeSignedIn, geminiSignedIn;
    bool claudeSigningIn, geminiSigningIn;
    DateTimeOffset otherSignInsCheckedAt;

    FileSystemWatcher? loginHistoryWatcher;
    long loginHistoryOffset;

    public ProviderSignInState ChatGptSignInState =>
        ProviderSignIn.ChatGpt(ProxyState, ProxySignedIn, ProxyBusy, ProxyControllable, signInHold.Holds(DateTimeOffset.Now));

    public ProviderSignInState SignInStateOf(string? provider) => provider switch
    {
        "anthropic" => ProviderSignIn.Simple("anthropic", claudeSignedIn, claudeSigningIn, Writable && ClaudeExe is not null),
        "gemini" => ProviderSignIn.Simple("gemini", geminiSignedIn, geminiSigningIn, Writable && AgyExe is not null),
        "chatgpt" => ChatGptSignInState,
        _ => new ProviderSignInState(provider ?? "", SignInKind.Unknown, false),
    };

    string? ClaudeExe =>
        Environment.GetEnvironmentVariable("REFRAME_ANTHROPIC_CLAUDE_BIN") is { Length: > 0 } pinned && File.Exists(pinned)
            ? pinned
            : Settings.FindClaude(null, Environment.GetEnvironmentVariable("PATH"), Environment.GetEnvironmentVariable("PATHEXT"));

    string? AgyExe => ModelCatalog.FindAgy(Environment.GetEnvironmentVariable, File.Exists);

    /// <summary>Triggers one immediate ChatGPT sign-in check (for example after an API "Not authenticated" error).</summary>
    public void CheckSignInNow()
    {
        if (Fixture is not null || checkingSignInNow || proxyBusy is not null) return;
        _ = CheckSignInNowAsync();
    }

    async Task CheckSignInNowAsync()
    {
        checkingSignInNow = true;
        try
        {
            await CheckSignInAsync();
        }
        finally
        {
            checkingSignInNow = false;
        }
    }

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

    async Task CheckOtherSignInsAsync()
    {
        if (Fixture is not null || DateTimeOffset.Now - otherSignInsCheckedAt <= SignInEvery) return;
        otherSignInsCheckedAt = DateTimeOffset.Now;
        var changed = false;

        if (!claudeSigningIn && ClaudeExe is { } claude && State.Sessions.Values.Any(r => r.Launch.Provider == "anthropic"))
        {
            var now = await Task.Run(() => ProviderSignIn.CheckClaudeStatus(claude, TimeSpan.FromSeconds(15)));
            if (now is not null && now != claudeSignedIn)
            {
                claudeSignedIn = now;
                changed = true;
                Trace.WriteLine($"signin: Claude {(now == true ? "signed in" : "signed out")}");
            }
        }

        if (!geminiSigningIn && AgyExe is { } agy && State.Sessions.Values.Any(r => r.Launch.Provider == "gemini"))
        {
            var now = await Task.Run(() => ProviderSignIn.CheckAgyStatus(agy, TimeSpan.FromSeconds(15)));
            if (now is not null && now != geminiSignedIn)
            {
                geminiSignedIn = now;
                changed = true;
                Trace.WriteLine($"signin: Gemini {(now == true ? "signed in" : "signed out")}");
            }
        }

        if (changed) ProxyChanged?.Invoke();
    }

    async Task SignInClaudeAsync()
    {
        if (claudeSigningIn || !Writable || ClaudeExe is not { } exe) return;
        claudeSigningIn = true;
        ProxyChanged?.Invoke();
        try
        {
            await RunCliLoginAsync(exe, "auth login", "Claude");
        }
        finally
        {
            claudeSigningIn = false;
            claudeSignedIn = await Task.Run(() => ProviderSignIn.CheckClaudeStatus(exe, TimeSpan.FromSeconds(15))) ?? claudeSignedIn;
            ProxyChanged?.Invoke();
        }
    }

    async Task SignInGeminiAsync()
    {
        if (geminiSigningIn || !Writable || AgyExe is not { } exe) return;
        geminiSigningIn = true;
        ProxyChanged?.Invoke();
        try
        {
            await RunCliLoginAsync(exe, "login", "Gemini");
        }
        finally
        {
            geminiSigningIn = false;
            geminiSignedIn = await Task.Run(() => ProviderSignIn.CheckAgyStatus(exe, TimeSpan.FromSeconds(15))) ?? geminiSignedIn;
            ProxyChanged?.Invoke();
        }
    }

    static async Task RunCliLoginAsync(string exe, string args, string label)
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
            watcher.Changed += (_, _) => OnLoginHistoryChanged(file);
            watcher.EnableRaisingEvents = true;
            loginHistoryWatcher = watcher;
        }
        catch (IOException)
        {
        }
    }

    void StopLoginWatch()
    {
        loginHistoryWatcher?.Dispose();
        loginHistoryWatcher = null;
    }

    void OnLoginHistoryChanged(string file)
    {
        if (ChatGptSignInState.Kind != SignInKind.SignedOut) return;
        var lines = new List<string>();
        try
        {
            using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            if (stream.Length < loginHistoryOffset) loginHistoryOffset = 0;
            if (stream.Length == loginHistoryOffset) return;
            stream.Seek(loginHistoryOffset, SeekOrigin.Begin);
            using var reader = new StreamReader(stream, Encoding.UTF8);
            while (reader.ReadLine() is { } line) lines.Add(line);
            loginHistoryOffset = stream.Position;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return;
        }

        foreach (var sessionId in ProviderSignIn.LoginSessionsInHistoryLines(lines))
        {
            var isChatGpt = State.Sessions.Values.Any(r => r.Launch.Provider == "chatgpt" && r.ClaudeSessionId == sessionId);
            if (!isChatGpt) continue;
            Trace.WriteLine($"signin: /login typed in ChatGPT thread {sessionId} while ChatGPT is signed out");
            toasts?.Show(ProviderSignIn.SignInToastAction, "Wrong sign-in for ChatGPT",
                "/login signs in to Anthropic, not ChatGPT. Click here or the ChatGPT button at the top right to sign in.");
            break;
        }
    }
}
