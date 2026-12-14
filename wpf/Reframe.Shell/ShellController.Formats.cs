using System.Collections.Concurrent;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class ShellController
{
    static readonly ProviderFormats Formats = new();
    // Winget can replace agy in the same folder. Probe once per executable generation, not once per thread.
    static readonly ConcurrentDictionary<(string Exe, DateTime Written), Lazy<Task<string?>>> AgyVersions = new();

    static void NoteClientFormat(bool agy, string? version)
    {
        if (Formats.Notice(agy, version) is { } notice) Trace.WriteLine(notice);
    }

    void CheckClientFormat(int pid, bool agy)
    {
        if (pid <= 0 || Fixture is not null || Quitting) return;
        // Version discovery is diagnostic only; keep it off the launch and UI paths.
        _ = Task.Run(async () =>
        {
            try
            {
                var exe = ExecutableOf(pid);
                var name = agy ? "agy.exe" : "claude.exe";
                if (exe is null || !string.Equals(Path.GetFileName(exe), name, StringComparison.OrdinalIgnoreCase)) return;
                var version = agy
                    ? await AgyVersions.GetOrAdd((exe, File.GetLastWriteTimeUtc(exe)),
                        key => new Lazy<Task<string?>>(() => AgyVersionAsync(key.Exe))).Value
                    : ClaudeVersion(exe);
                NoteClientFormat(agy, version);
            }
            catch (Exception e) when (e is Win32Exception or InvalidOperationException or IOException or UnauthorizedAccessException or ArgumentException)
            {
                // The client may have exited or may not report a version. Never affect the thread's start.
            }
        });
    }

    static string? ClaudeVersion(string exe)
    {
        var info = FileVersionInfo.GetVersionInfo(exe);
        if (Version.TryParse(info.ProductVersion, out _)) return info.ProductVersion;
        if (Version.TryParse(info.FileVersion, out _)) return info.FileVersion;
        // The adopted client's folder names its version before the hash, like the tile header does.
        return Path.GetFileName(Path.GetDirectoryName(exe))?.Split('-', 2)[0];
    }

    static async Task<string?> AgyVersionAsync(string exe)
    {
        // agy's Windows executable has no version resource. Ask the exact client the host started.
        var start = new ProcessStartInfo(exe)
        {
            UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardInput = true, RedirectStandardOutput = true, RedirectStandardError = true,
            WorkingDirectory = Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
        };
        start.ArgumentList.Add("--version");
        start.Environment["AGY_CLI_DISABLE_AUTO_UPDATE"] = "true";
        using var process = Process.Start(start);
        if (process is null) return null;
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        try
        {
            process.StandardInput.Close();
            var version = await process.StandardOutput.ReadLineAsync(timeout.Token);
            await process.WaitForExitAsync(timeout.Token);
            return process.ExitCode == 0 ? version : null;
        }
        catch (OperationCanceledException)
        {
            if (!process.HasExited) process.Kill(entireProcessTree: true);
            return null;
        }
    }
}
