using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>Restarts the shell into a release the deploy script installed while it ran (<see cref="UpdateWatch"/>). The
/// sessions keep running in their host; the new shell attaches to it. It waits until no Reframe window is on screen.</summary>
sealed partial class ShellController
{
    DispatcherTimer? updateTimer;
    string? updateAnnounced;

    void StartUpdateWatch()
    {
        if (Fixture is not null || UpdateWatch.ActiveFile(AppContext.BaseDirectory) is null) return;
        updateTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(30) };
        updateTimer.Tick += (_, _) => CheckForUpdate();
        updateTimer.Start();
    }

    /// <summary>The release the deploy script installed after this shell started, or null.</summary>
    static InstalledUpdate? PendingUpdate()
    {
        if (UpdateWatch.ActiveFile(AppContext.BaseDirectory) is not { } file) return null;
        try
        {
            return UpdateWatch.Pending(File.ReadAllText(file), AboutDialog.Version, File.Exists);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    void CheckForUpdate()
    {
        if (Quitting || ChatBatchRunning || PendingUpdate() is not { } update) return;
        if (!State.Preferences.CheckForUpdates)
        {
            Announce(update, "Restart Reframe to use it.");
            return;
        }
        // A window on screen is in use, focused or not (watching output in a window beside another app is using it). Restart only
        // when every window is hidden or minimized, or when nobody has touched the keyboard or mouse for half an hour.
        if (windows.Values.Any(w => w.OnScreen) && InputIdle() < TimeSpan.FromMinutes(30))
        {
            Announce(update, "Reframe restarts into it once its windows are minimized or closed to the tray, or use Reload in the tray.");
            return;
        }
        Restart(update);
    }

    /// <summary>How long since the last keyboard or mouse input anywhere in the session (GetLastInputInfo).</summary>
    static TimeSpan InputIdle()
    {
        var info = new LASTINPUTINFO { cbSize = (uint)Marshal.SizeOf<LASTINPUTINFO>() };
        if (!GetLastInputInfo(ref info)) return TimeSpan.Zero;
        return TimeSpan.FromMilliseconds(unchecked((uint)Environment.TickCount - info.dwTime));
    }

    [StructLayout(LayoutKind.Sequential)]
    struct LASTINPUTINFO
    {
        public uint cbSize;
        public uint dwTime;
    }

    [DllImport("user32.dll")]
    static extern bool GetLastInputInfo(ref LASTINPUTINFO info);

    void Announce(InstalledUpdate update, string body)
    {
        if (updateAnnounced == update.Version) return;
        updateAnnounced = update.Version;
        toasts?.Show("", $"Update installed: {update.Version}", body);
    }

    /// <summary>The tray's Reload: the shell starts again as its shortcut starts it. A managed start (REFRAME_APP_LAUNCHER) runs
    /// that launcher once this shell has gone (hash checks, client adoption, the installed release and its pins); without one the
    /// shell restarts into the installed update, or itself. The sessions keep running in their host.</summary>
    void Reload()
    {
        if (Quitting) return;
        if (StartReplacement(null)) _ = QuitAsync();
    }

    /// <summary>Starts the shell that takes this one's place (it waits for this one to go), as Reload does; false when
    /// none could be started. <paramref name="why"/>: the notification says why Reframe restarts.</summary>
    bool StartReplacement(string? why)
    {
        if (Environment.ProcessPath is not { } exe) return false;
        if (Environment.GetEnvironmentVariable("REFRAME_APP_LAUNCHER") is { Length: > 0 } launcher && Path.IsPathFullyQualified(launcher)
            && launcher.EndsWith(".vbs", StringComparison.OrdinalIgnoreCase) && File.Exists(launcher))
        {
            System.Diagnostics.Trace.WriteLine($"update: reload through {launcher}");
            // The launcher picks the release to start, so there is no version to name here.
            if (!StartShell(new InstalledUpdate(AboutDialog.Version, exe), [App.RelaunchArgument, launcher], throughLauncher: true)) return false;
        }
        else if (!StartShell(PendingUpdate() ?? new InstalledUpdate(AboutDialog.Version, exe))) return false;
        // The launcher checks the release and the clients before the shell is back (up to about 20 s): say so, or it looks like a crash.
        toasts?.Show("", why is null ? "Reframe is reloading" : "Reframe is restarting",
            $"{(why is null ? "" : why + " ")}It comes back in a few seconds. Your sessions keep running.");
        return true;
    }

    /// <summary>The environment variable a shell restarted after its render thread failed is started with: when, in Unix
    /// milliseconds, followed by ":notified" when this shell's notification said so (App reads it, and takes it out of
    /// its own environment).</summary>
    public const string RenderRestartVariable = "REFRAME_RENDER_RESTARTED";

    /// <summary>The longest the old shell takes to go once a new one is started for a failed render thread; the new
    /// shell waits longer for it (App.OnStartup's --after-pid), so it never hands over to the old one.</summary>
    public static readonly TimeSpan RenderRestartDeadline = TimeSpan.FromSeconds(45);

    /// <summary>True once the start is done: until then a failed render thread restarts the shell without saving (a state
    /// made halfway would be).</summary>
    public bool Started { get; private set; }

    /// <summary>WPF's render thread failed (App.WatchFaults): no window can paint again, so the shell restarts as the
    /// tray's Reload does. After the start it quits as any quit does (state, queue, unsent drafts kept; no wake-up task,
    /// as the new shell starts at once); during the start it only ends, as a failed start always did. Should no new
    /// shell start, it still quits (the sessions keep running) and says so. Closing windows that cannot render may stop
    /// the quit halfway, so the process ends after <see cref="RenderRestartDeadline"/> regardless. Without
    /// <paramref name="relaunch"/> (the render thread failed again right after such a restart) no new shell is started.</summary>
    public void RestartAfterRenderFailure(bool relaunch = true)
    {
        if (Quitting)
        {
            EndAfterDeadline();
            return;
        }
        // Armed before the new shell and the notification (which can take long): the new shell waits longer.
        if (Started) EndAfterDeadline();
        var started = false;
        if (relaunch)
            try
            {
                var at = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds().ToString();
                Environment.SetEnvironmentVariable(RenderRestartVariable, toasts is null ? at : at + ":notified");
                started = StartReplacement("The graphics driver reset and Reframe's windows could not draw any more.");
            }
            catch (Exception error)
            {
                System.Diagnostics.Trace.WriteLine($"ui: no new shell could be started: {UiFaults.Describe(error, 4)}");
            }
        if (!started)
        {
            const string StartAgain = "The graphics driver reset and Reframe's windows could not draw any more. Start Reframe again; your sessions keep running.";
            System.Diagnostics.Trace.WriteLine("ui: no new shell started after the render thread failed; Reframe quits (its sessions keep running)");
            if (toasts is not null) toasts.Show("", "Reframe stopped", StartAgain);
            // Still starting (no notifications yet): a message box, drawn by Windows, not by the failed renderer.
            else System.Windows.MessageBox.Show(StartAgain, "Reframe stopped", System.Windows.MessageBoxButton.OK, System.Windows.MessageBoxImage.Warning);
        }
        if (!Started)
        {
            // No toast was shown (none yet), and the message box has been answered.
            EndAfterDeadline();
            _ = EndFailedStartAsync();
            return;
        }
        noWakeTask = started;
        _ = QuitAsync();
    }

    async Task EndFailedStartAsync()
    {
        await KeepWhatWaitsAfterFailedStartAsync();
        System.Windows.Application.Current.Shutdown(1);
    }

    static void EndAfterDeadline() => _ = Task.Delay(RenderRestartDeadline).ContinueWith(_ =>
    {
        try
        {
            // The log line gets a second at most: the exit never waits on it.
            Task.Run(() =>
            {
                System.Diagnostics.Trace.WriteLine($"ui: the shell had not gone {RenderRestartDeadline.TotalSeconds:0} s after its render thread failed; it ends now");
                System.Diagnostics.Trace.Flush();
            }).Wait(TimeSpan.FromSeconds(1));
        }
        catch (AggregateException)
        {
        }
        finally
        {
            Environment.Exit(1);
        }
    }, TaskScheduler.Default);

    void Restart(InstalledUpdate update)
    {
        if (StartShell(update)) _ = QuitAsync();
    }

    bool StartShell(InstalledUpdate update, IReadOnlyList<string>? arguments = null, bool throughLauncher = false)
    {
        System.Diagnostics.Trace.WriteLine(throughLauncher ? "update: restarting through the launcher" : $"update: restarting into {update.Version}");
        var start = new ProcessStartInfo(update.Executable) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(update.Executable)! };
        foreach (var a in arguments ?? Environment.GetCommandLineArgs().Skip(1).ToArray()) start.ArgumentList.Add(a);
        start.ArgumentList.Add("--after-pid");
        start.ArgumentList.Add(Environment.ProcessId.ToString());
        try
        {
            Process.Start(start);
            return true;
        }
        catch (Exception error) when (error is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            System.Diagnostics.Trace.WriteLine($"update: could not start {update.Version}: {error.Message}");
            return false;
        }
    }
}
