using System.ComponentModel;
using System.Diagnostics;
using System.Text;

namespace Reframe.Shell.Core;

/// <summary>What a command-line tool answered. <paramref name="ExitCode"/> is null when it did not start or was stopped.</summary>
public sealed record ToolAnswer(int? ExitCode, string Output, string Error, bool TimedOut = false);

/// <summary>Runs a command-line tool (gh, the file index) without a window, with a time limit, and reads its answer.</summary>
public static class ToolProcess
{
    const int OutputCap = 16 * 1024 * 1024, ErrorCap = 64 * 1024;

    /// <summary>Throws only when <paramref name="ct"/> is cancelled.</summary>
    public static async Task<ToolAnswer> RunAsync(string tool, IEnumerable<string> args, TimeSpan limit, CancellationToken ct = default)
    {
        var info = new ProcessStartInfo(tool)
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8,
        };
        foreach (var arg in args) info.ArgumentList.Add(arg);

        ct.ThrowIfCancellationRequested();
        Process? process;
        try
        {
            process = Process.Start(info);
        }
        catch (Exception e) when (e is Win32Exception or InvalidOperationException or IOException)
        {
            return new ToolAnswer(null, "", e.Message);
        }
        if (process is null) return new ToolAnswer(null, "", "");

        using (process)
        {
            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
            // Stopped where the cancellation is asked for, as nothing goes on after it when reframe quits.
            using var stop = timeout.Token.Register(() => Stop(process));
            process.StandardInput.Close();
            var output = ReadCappedAsync(process.StandardOutput, OutputCap);
            var error = ReadCappedAsync(process.StandardError, ErrorCap);
            timeout.CancelAfter(limit);
            try
            {
                await process.WaitForExitAsync(timeout.Token);
            }
            catch (OperationCanceledException)
            {
                if (ct.IsCancellationRequested) throw;
                return new ToolAnswer(null, "", "", TimedOut: true);
            }
            return new ToolAnswer(process.ExitCode, await output, await error);
        }
    }

    static void Stop(Process process)
    {
        try
        {
            process.Kill(entireProcessTree: true);
        }
        catch (Exception e) when (e is InvalidOperationException or Win32Exception or AggregateException)
        {
            // It ended by itself.
        }
    }

    static async Task<string> ReadCappedAsync(StreamReader reader, int cap)
    {
        var sb = new StringBuilder();
        var buffer = new char[4096];
        int read;
        while ((read = await reader.ReadAsync(buffer, 0, buffer.Length)) > 0)
        {
            var room = cap - sb.Length;
            if (room <= 0) continue;
            sb.Append(buffer, 0, Math.Min(read, room));
        }
        return sb.ToString();
    }
}
