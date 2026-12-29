using System.Diagnostics;
using System.Text.Json;

namespace Reframe.Shell.Core;

/// <summary>The sign-in and reachability state of a provider, shared by the title bar, tile headers, chat view headers,
/// proxy row and toasts.</summary>
public enum SignInKind
{
    Unknown,
    Fine,
    SignedOut,
    WaitingForBrowser,
    ProxyOffline,
}

/// <summary>One state object for a provider's sign-in button and warnings. Unknown and Fine show no warning.</summary>
public sealed record ProviderSignInState(string Provider, SignInKind Kind, bool Controllable)
{
    public bool ShowsButton => Kind is SignInKind.SignedOut or SignInKind.WaitingForBrowser or SignInKind.ProxyOffline;

    public bool CanClick => Controllable && Kind is SignInKind.SignedOut or SignInKind.ProxyOffline;

    public string Label => Provider switch
    {
        "anthropic" => "Claude",
        "gemini" => "Gemini",
        _ => "ChatGPT",
    };

    /// <summary>The mark drawn inside the badge dot so it is readable without colour vision.</summary>
    public string BadgeMark => Kind switch
    {
        SignInKind.SignedOut or SignInKind.ProxyOffline => "!",
        SignInKind.WaitingForBrowser => "…",
        _ => "",
    };

    public string Tooltip => Kind switch
    {
        SignInKind.SignedOut => $"{Label} signed out: its threads get no answers. Click to sign in",
        SignInKind.WaitingForBrowser => $"{Label} sign-in waiting for the browser",
        SignInKind.ProxyOffline => $"{Label} proxy offline: its threads get no answers. Click to start it",
        _ => "",
    };

    public string AccessibleName => Tooltip;
}

/// <summary>Computes <see cref="ProviderSignInState"/> for each provider, parses CLI auth status commands without reading
/// credential files, and detects typed <c>/login</c> commands in Claude Code's history.</summary>
public static class ProviderSignIn
{
    public const string SignInToastAction = "action:chatgpt-signin";
    public const string ProxyStartToastAction = "action:chatgpt-proxy-start";

    public static ProviderSignInState ChatGpt(ProxyState proxyState, bool? signedIn, string? busy, bool controllable, bool signInHeld = false)
    {
        if (busy is not null && busy.StartsWith("Signing in", StringComparison.OrdinalIgnoreCase))
            return new ProviderSignInState("chatgpt", SignInKind.WaitingForBrowser, false);
        if (proxyState == ProxyState.Down)
            return new ProviderSignInState("chatgpt", SignInKind.ProxyOffline, controllable && busy is null);
        if (signInHeld)
            return new ProviderSignInState("chatgpt", SignInKind.SignedOut, controllable && busy is null);
        if (proxyState == ProxyState.Unknown)
            return new ProviderSignInState("chatgpt", SignInKind.Unknown, controllable);
        return signedIn switch
        {
            false => new ProviderSignInState("chatgpt", SignInKind.SignedOut, controllable && busy is null),
            true => new ProviderSignInState("chatgpt", SignInKind.Fine, controllable),
            null => new ProviderSignInState("chatgpt", SignInKind.Unknown, controllable),
        };
    }

    public static ProviderSignInState Simple(string provider, bool? signedIn, bool signingIn, bool controllable)
    {
        if (signingIn) return new ProviderSignInState(provider, SignInKind.WaitingForBrowser, false);
        return signedIn switch
        {
            false => new ProviderSignInState(provider, SignInKind.SignedOut, controllable),
            true => new ProviderSignInState(provider, SignInKind.Fine, controllable),
            null => new ProviderSignInState(provider, SignInKind.Unknown, controllable),
        };
    }

    /// <summary>Parses <c>claude auth status --json</c>: true when <c>loggedIn</c> is true, false when false, null otherwise.</summary>
    public static bool? ReadClaudeAuthStatus(int exitCode, string output)
    {
        if (string.IsNullOrWhiteSpace(output)) return null;
        try
        {
            using var doc = JsonDocument.Parse(output);
            if (doc.RootElement.ValueKind == JsonValueKind.Object &&
                doc.RootElement.TryGetProperty("loggedIn", out var prop) &&
                prop.ValueKind is JsonValueKind.True or JsonValueKind.False)
            {
                return prop.GetBoolean();
            }
        }
        catch (JsonException)
        {
        }
        return exitCode == 0 ? true : null;
    }

    /// <summary>Parses <c>agy login --status</c>: exit 0 is signed in, exit 1 is signed out, anything else is unknown.</summary>
    public static bool? ReadAgyLoginStatus(int exitCode, string output) => exitCode switch
    {
        0 => true,
        1 => false,
        _ => null,
    };

    public static bool? CheckClaudeStatus(string exe, TimeSpan timeout) =>
        RunStatus(exe, "auth status --json", timeout, ReadClaudeAuthStatus);

    public static bool? CheckAgyStatus(string exe, TimeSpan timeout) =>
        RunStatus(exe, "login --status", timeout, ReadAgyLoginStatus);

    static bool? RunStatus(string exe, string args, TimeSpan timeout, Func<int, string, bool?> parse)
    {
        try
        {
            var info = new ProcessStartInfo(exe, args)
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
                WorkingDirectory = Path.GetDirectoryName(exe) ?? Environment.CurrentDirectory,
            };
            using var process = Process.Start(info);
            if (process is null) return null;
            var output = process.StandardOutput.ReadToEndAsync();
            var error = process.StandardError.ReadToEndAsync();
            if (!process.WaitForExit(timeout))
            {
                try { process.Kill(); } catch (InvalidOperationException) { }
                return null;
            }
            return parse(process.ExitCode, output.Result + "\n" + error.Result);
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or IOException or InvalidOperationException)
        {
            return null;
        }
    }

    /// <summary>True when a typed prompt in Claude Code's history is <c>/login</c>.</summary>
    public static bool IsLoginCommand(string? display)
    {
        if (string.IsNullOrWhiteSpace(display)) return false;
        var trimmed = display.Trim();
        return trimmed.Equals("/login", StringComparison.OrdinalIgnoreCase) ||
               trimmed.StartsWith("/login ", StringComparison.OrdinalIgnoreCase);
    }

    /// <summary>Returns the <c>sessionId</c> of each JSONL line in <c>history.jsonl</c> whose <c>display</c> is <c>/login</c>.</summary>
    public static IReadOnlyList<string> LoginSessionsInHistoryLines(IEnumerable<string> lines)
    {
        var matches = new List<string>();
        foreach (var line in lines)
        {
            if (string.IsNullOrWhiteSpace(line) || !line.Contains("/login", StringComparison.OrdinalIgnoreCase)) continue;
            try
            {
                using var doc = JsonDocument.Parse(line);
                if (doc.RootElement.ValueKind != JsonValueKind.Object) continue;
                var display = doc.RootElement.TryGetProperty("display", out var d) && d.ValueKind == JsonValueKind.String ? d.GetString() : null;
                if (!IsLoginCommand(display)) continue;
                if (doc.RootElement.TryGetProperty("sessionId", out var s) && s.ValueKind == JsonValueKind.String && s.GetString() is { Length: > 0 } id)
                    matches.Add(id);
            }
            catch (JsonException)
            {
            }
        }
        return matches;
    }
}
