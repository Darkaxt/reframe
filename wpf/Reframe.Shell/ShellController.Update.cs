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
        catch (IOException)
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
    void Reload(string? why = null)
    {
        if (Quitting || Environment.ProcessPath is not { } exe) return;
        if (why is not null) toasts?.Show("", "Reframe is restarting", $"{why} It comes back in a few seconds. Your sessions keep running.");
        if (Environment.GetEnvironmentVariable("REFRAME_APP_LAUNCHER") is { Length: > 0 } launcher && Path.IsPathFullyQualified(launcher)
            && launcher.EndsWith(".vbs", StringComparison.OrdinalIgnoreCase) && File.Exists(launcher))
        {
            System.Diagnostics.Trace.WriteLine($"update: reload through {launcher}");
            // The launcher checks the release and the clients before the shell is back (up to about 20 s): say so, or it looks like a crash.
            if (why is null) toasts?.Show("", "Reframe is reloading", "It comes back in a few seconds. Your sessions keep running.");
            // The launcher picks the release to start, so there is no version to name here.
            Restart(new InstalledUpdate(AboutDialog.Version, exe), [App.RelaunchArgument, launcher], throughLauncher: true);
            return;
        }
        Restart(PendingUpdate() ?? new InstalledUpdate(AboutDialog.Version, exe));
    }

    /// <summary>WPF's render thread failed (App.WatchFaults): no window can paint again, so the shell restarts as the tray's
    /// Reload does, keeping its queue and state as any quit does. Closing windows that cannot render may throw and stop
    /// that quit halfway, so the process ends after 15 s regardless, before the new shell (which waits for this one) gives
    /// up and hands over to it.</summary>
    public void RestartAfterRenderFailure()
    {
        _ = Task.Delay(TimeSpan.FromSeconds(15)).ContinueWith(_ =>
        {
            System.Diagnostics.Trace.WriteLine("ui: the shell had not finished quitting 15 s after its render thread failed; it ends now");
            System.Diagnostics.Trace.Flush();
            Environment.Exit(1);
        }, TaskScheduler.Default);
        if (Quitting) return;
        Reload("The graphics driver reset and Reframe's windows could not draw any more.");
    }

    void Restart(InstalledUpdate update, IReadOnlyList<string>? arguments = null, bool throughLauncher = false)
    {
        System.Diagnostics.Trace.WriteLine(throughLauncher ? "update: restarting through the launcher" : $"update: restarting into {update.Version}");
        var start = new ProcessStartInfo(update.Executable) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(update.Executable)! };
        foreach (var a in arguments ?? Environment.GetCommandLineArgs().Skip(1).ToArray()) start.ArgumentList.Add(a);
        start.ArgumentList.Add("--after-pid");
        start.ArgumentList.Add(Environment.ProcessId.ToString());
        try
        {
            Process.Start(start);
        }
        catch (Exception error) when (error is System.ComponentModel.Win32Exception or InvalidOperationException)
        {
            System.Diagnostics.Trace.WriteLine($"update: could not start {update.Version}: {error.Message}");
            return;
        }
        _ = QuitAsync();
    }
}
