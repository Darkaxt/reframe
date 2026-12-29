using System.Diagnostics;
using System.IO;
using System.Text;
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

    /// <summary>The mark drawn inside the badge so it is readable without colour vision.</summary>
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

/// <summary>Computes <see cref="ProviderSignInState"/> for each provider, parses Gemini's <c>agy login --status</c>,
/// and detects typed <c>/login</c> commands in Claude Code's history.</summary>
public static class ProviderSignIn
{
    public const string SignInToastAction = "action:chatgpt-signin";
    public const string ProxyStartToastAction = "action:chatgpt-proxy-start";

    /// <summary>Effective provider of an existing session record (defaulting null to ChatGPT, matching the terminal
    /// header); null when the record itself is missing (#974).</summary>
    public static string? ProviderOf(SessionRecord? record) => record is null ? null : record.Launch.Provider ?? "chatgpt";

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

    /// <summary>Parses <c>agy login --status</c>: exit 0 is signed in, exit 1 is signed out, anything else is unknown.</summary>
    public static bool? ReadAgyLoginStatus(int exitCode, string output) => exitCode switch
    {
        0 => true,
        1 => false,
        _ => null,
    };

    public static bool? CheckAgyStatus(string exe, TimeSpan timeout)
    {
        try
        {
            var info = new ProcessStartInfo(exe, "login --status")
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
            return ReadAgyLoginStatus(process.ExitCode, output.Result + "\n" + error.Result);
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

    /// <summary>Reads only complete newline-terminated lines from <paramref name="file"/> starting at <paramref name="offset"/>
    /// (resetting to 0 if the file was truncated). Leaves <paramref name="offset"/> at the end of the last complete line so
    /// a half-written line is not lost.</summary>
    public static (IReadOnlyList<string> Sessions, long NextOffset) ReadLoginHistory(string file, long offset)
    {
        using var stream = new FileStream(file, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
        if (stream.Length < offset) offset = 0;
        var available = stream.Length - offset;
        if (available <= 0) return ([], offset);
        var buffer = new byte[available];
        stream.Seek(offset, SeekOrigin.Begin);
        var read = 0;
        while (read < buffer.Length)
        {
            var n = stream.Read(buffer, read, buffer.Length - read);
            if (n == 0) break;
            read += n;
        }
        if (read == 0) return ([], offset);
        var lastNewline = Array.LastIndexOf(buffer, (byte)'\n', read - 1);
        if (lastNewline < 0) return ([], offset);
        var completeLength = lastNewline + 1;
        var text = Encoding.UTF8.GetString(buffer, 0, completeLength);
        return (LoginSessionsInHistoryLines(text.Split('\n')), offset + completeLength);
    }
}
