using System.Diagnostics;

namespace Reframe.Shell.Core;

/// <summary>The proxy's ChatGPT sign-in as its own CLI tells it (<c>claude-code-proxy codex auth status</c>): local, no
/// request reaches the model. Its output is not kept or logged.</summary>
public static class ProxySignIn
{
    /// <summary>Signed in (true), signed out (false) or not known (null: the command failed or said something else).</summary>
    public static bool? Read(int exitCode, string output)
    {
        if (output.Contains("Not authenticated", StringComparison.OrdinalIgnoreCase) || output.Contains("expired", StringComparison.OrdinalIgnoreCase)) return false;
        return exitCode == 0 ? true : null;
    }

    public static bool? Status(string exe, TimeSpan timeout)
    {
        try
        {
            var info = new ProcessStartInfo(exe, "codex auth status")
            {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true,
                WorkingDirectory = Path.GetDirectoryName(exe)!,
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
            return Read(process.ExitCode, output.Result + "\n" + error.Result);
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or IOException or InvalidOperationException)
        {
            return null;
        }
    }
}
