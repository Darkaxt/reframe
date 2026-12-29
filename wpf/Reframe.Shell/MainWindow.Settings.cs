using System.Windows;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Settings (gear, Ctrl+,), About (info) and the subscription quota at the foot of the session list. Preferences are
/// applied as app.ts's set-preferences (Settings.Apply) and saved through the state store; <see cref="PreferencesApplied"/>
/// tells the rest of the window (the terminals' text size) about a change. The Claude quota comes from the status line
/// input of reframe's Anthropic sessions (the host forwards it; <see cref="ShellController.Quotas"/>), the others
/// from the host's <c>quota.codex</c> (its own quota monitor): the shell reads no credentials and asks no usage API.
/// </summary>
public partial class MainWindow
{
    /// <summary>The quota is asked for every five minutes (the host reads Codex again when its reading is due).</summary>
    static readonly TimeSpan QuotaPoll = TimeSpan.FromMinutes(5);

    QuotaBoard quota => shell.Quotas;
    ModalHost? modal;
    SettingsDialog? settingsDialog;
    Autostart? autostart;
    bool? gpuAtStart;
    DispatcherTimer? quotaTimer;
    DateTime quotaReadAt = DateTime.MinValue;

    /// <summary>Raised after preferences changed and were saved (S6 applies the text size to the terminals).</summary>
    public event Action<Preferences>? PreferencesApplied;

    void SettingsKeys(KeyEventArgs e)
    {
        if (e.Key == Key.OemComma && Keyboard.Modifiers == ModifierKeys.Control)
        {
            e.Handled = true;
            OpenSettings();
        }
    }

    bool Capturing => App.CaptureDir is not null;

    SettingsContext SettingsContextOf()
    {
        gpuAtStart ??= Capturing ? state.Preferences.GpuAcceleration : App.GpuAccelerated;
        // The shell's own login entry, named after its profile, unless managed (S14): then reframe's own (the app id's);
        // none in a capture.
        if (!Capturing && Environment.ProcessPath is { } exe) autostart ??= new Autostart(new RegistryRunKeys(), App.ProfileDir, exe, App.ManagedAppId);
        return new SettingsContext
        {
            State = () => state,
            Set = SetPreferences,
            Restore = RestoreHidden,
            Unexclude = ids =>
            {
                if (!Writable || !ShellActions.Unexclude(state, ids)) return;
                Saved();
                settingsDialog?.Refresh();
            },
            Autostart = Capturing ? null : autostart,
            GpuAccelerated = gpuAtStart.Value,
            ManagedClients = ManagedClientsOfEnvironment(),
            FindClaude = Capturing ? null : chosen => Settings.FindClaude(chosen, Environment.GetEnvironmentVariable("PATH"), Environment.GetEnvironmentVariable("PATHEXT")),
            Capture = Capturing,
        };
    }

    /// <summary>The CLIs this shell was started with (the launch config's pins), per provider: the ChatGPT one, then the Anthropic one.</summary>
    static IReadOnlyList<(string Provider, string Path, bool Adopted)> ManagedClientsOfEnvironment()
    {
        var adopted = !string.IsNullOrEmpty(Environment.GetEnvironmentVariable("REFRAME_CLIENT_ADOPTION"));
        var list = new List<(string, string, bool)>();
        foreach (var (provider, variable) in new[] { ("chatgpt", "REFRAME_CLAUDE_BIN"), ("anthropic", "REFRAME_ANTHROPIC_CLAUDE_BIN") })
            if (Environment.GetEnvironmentVariable(variable) is { Length: > 0 } path) list.Add((provider, path, adopted));
        return list;
    }

    /// <summary>reframe:set-preferences: applied as app.ts checks it, saved when something changed.</summary>
    bool SetPreferences(PreferencesPatch patch)
    {
        var before = StateValues.Providers.ToDictionary(p => p, p => NewSession.DefaultsFor(state.Preferences, p));
        if (!Writable || !Settings.Apply(state.Preferences, patch)) return false;
        shell.FollowDefaults(before);
        Saved();
        if (patch.LedgerFolders is not null) shell.WriteLedgerRoots();
        // The terminals take the new text size at once (S6's path for a saved size).
        if (patch.FontSize is not null) FontSizeLoaded();
        PreferencesApplied?.Invoke(state.Preferences);
        foreach (var tile in tiles.Values) tile.Chat?.Invoke()?.StatusChanged();
        return true;
    }

    /// <summary>reframe:restore-hidden-threads: the threads (all of them for null) listed again.</summary>
    void RestoreHidden(IReadOnlyCollection<string>? ids)
    {
        if (!Writable || !ShellActions.Restore(state, ids)) return;
        Saved();
        settingsDialog?.Refresh();
    }

    void OpenSettings()
    {
        if (modal is not null) return;
        var dialog = new SettingsDialog(SettingsContextOf());
        settingsDialog = dialog;
        dialog.CloseRequested += CloseModal;
        ShowModal(dialog.Frame);
    }

    void OpenAbout()
    {
        if (modal is not null) return;
        var dialog = new AboutDialog();
        dialog.CloseRequested += CloseModal;
        ShowModal(dialog.Frame);
        if (!Capturing) Dispatcher.BeginInvoke(() => Keyboard.Focus(dialog.CloseButton), DispatcherPriority.Input);
    }

    void ShowModal(FrameworkElement frame)
    {
        modal = ModalHost.Show(frame, this, Capturing ? root : null);
        modal.Closed += () =>
        {
            modal = null;
            settingsDialog = null;
        };
    }

    void CloseModal() => modal?.Close();

    // ---------- quota ----------

    /// <summary>Asks the host for the quota now and every five minutes (after a failed Codex read, at the next minute),
    /// one ask at a time, and shows the "resets in" times anew every minute.</summary>
    void StartQuota()
    {
        if (services?.Offers("quota") != true) return;
        quotaTimer = new DispatcherTimer { Interval = TimeSpan.FromMinutes(1) };
        quotaTimer.Tick += async (_, _) =>
        {
            var due = quotaOutcome is null ? QuotaPoll : TimeSpan.FromMinutes(1);
            if (!quotaReading && DateTime.UtcNow - quotaReadAt >= due) await ReadQuotaAsync();
            else ShowQuota();
        };
        quotaTimer.Start();
        _ = ReadQuotaAsync();
    }

    /// <summary>How the last read went (null: it worked).</summary>
    string? quotaOutcome;
    bool quotaReading;

    async Task ReadQuotaAsync()
    {
        if (services is null) return;
        quotaReading = true;
        try
        {
            var (usage, error) = await services.QuotaAsync(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData));
            // Logged when it starts failing or fails differently, and when it works again (not every five minutes).
            var outcome = usage is null || error is not null ? $"quota read: {error ?? "no answer"}" : null;
            if (outcome != quotaOutcome)
            {
                System.Diagnostics.Trace.WriteLine($"quota: {outcome ?? "read again"}");
                quotaOutcome = outcome;
            }
            quota.ApplyCoordinator(usage, DateTimeOffset.Now.ToUnixTimeMilliseconds());
        }
        catch (HostServiceException e)
        {
            System.Diagnostics.Trace.WriteLine($"quota: {e.Code} {e.Message}");
            SetStatus(status + $" (quota: {e.Message})");
        }
        finally
        {
            // Counted from the read's end: a slow answer does not bring the next read closer.
            quotaReadAt = DateTime.UtcNow;
            quotaReading = false;
        }
        ShowQuota();
    }

    void ShowQuota()
    {
        quota.Expire(Now);
        sidebar.Quota.Show(quota.Shown, quota.Feed, Now);
    }

    /// <summary>Asks the proxy for ChatGPT's sign-in status right away (for example after an API "Not authenticated" error).</summary>
    public void CheckSignInNow() => shell.CheckSignInNow();

    void ShowProxy()
    {
        sidebar.Proxy.Show(shell.ProxyState, shell.ProxyAddress, shell.ProxyCheckedAt, shell.ChatGptSignInState, shell.ProxyControllable, shell.ProxyBusy);
        foreach (var button in signInButtons) button.Update(shell.SignInStateOf(button.Provider));
        foreach (var tile in tiles.Values)
        {
            tile.SignIn.Update(shell.SignInStateOf(tile.SignIn.Provider));
            tile.Chat?.Invoke()?.SignInChanged();
        }
    }

    /// <summary>The proxy row's buttons. Stopping or restarting cuts the running ChatGPT threads off from their model for a
    /// moment, so it is confirmed while any runs.</summary>
    void ProxyAction(string action)
    {
        if (action == "signin")
        {
            _ = shell.ProxySignInAsync();
            return;
        }
        var running = shell.ChatGptRunning;
        if (action != "start" && running > 0)
        {
            var verb = action == "stop" ? "Stop" : "Restart";
            if (!CloseWindowDialog.Confirm(this, null, $"{verb} the proxy?",
                $"{running} ChatGPT thread{(running == 1 ? " is" : "s are")} running and cannot reach {(running == 1 ? "its" : "their")} model while the proxy is down.", verb)) return;
        }
        _ = shell.ProxyActionAsync(action);
    }

    // ---------- capture ----------

    /// <summary>The "empty" fixture's states after main-empty: the quota (set as Electron's test hook sets it), About,
    /// and Settings one screenful per page.</summary>
    async Task CaptureDialogsAsync(HwndSource popup, string dir)
    {
        foreach (var q in fixture?.Quota ?? []) quota.Set(q);
        ShowQuota();
        await DiagCapture.SettleAsync(Dispatcher, 300);
        if (sidebar.Quota.IsVisible)
        {
            DiagCapture.Save(popup, root, dir, "quota");
            DiagCapture.Save(popup, sidebar.Quota, dir, "quota-panel");
        }

        OpenAbout();
        await DiagCapture.SettleAsync(Dispatcher, 500);
        DiagCapture.Save(popup, root, dir, "about", modal?.Overlay);
        CloseModal();

        OpenSettings();
        await DiagCapture.SettleAsync(Dispatcher, 500);
        if (settingsDialog is { } dialog)
        {
            var scroll = dialog.Scroll;
            foreach (var tab in dialog.Tabs)
            {
                dialog.ShowTab(tab);
                await DiagCapture.SettleAsync(Dispatcher, 300);
                var pages = Math.Max(1, (int)Math.Ceiling(scroll.ExtentHeight / Math.Max(1, scroll.ViewportHeight)));
                for (var i = 0; i < pages; i++)
                {
                    scroll.ScrollToVerticalOffset(Math.Min(i * scroll.ViewportHeight, scroll.ScrollableHeight));
                    await DiagCapture.SettleAsync(Dispatcher, 300);
                    DiagCapture.Save(popup, root, dir, tab == "general" ? $"settings-{i + 1}" : $"settings-{tab}-{i + 1}", modal?.Overlay);
                }
            }
        }
        CloseModal();
    }

    /// <summary>The "hidden" fixture: Settings opened (Ctrl+,) and scrolled to its Hidden threads.</summary>
    async Task CaptureHiddenAsync(HwndSource popup, string dir)
    {
        OpenSettings();
        await DiagCapture.SettleAsync(Dispatcher, 500);
        if (settingsDialog is not { } dialog) return;
        dialog.ShowTab("threads");
        dialog.Scroll.ScrollToEnd();
        await DiagCapture.SettleAsync(Dispatcher, 300);
        DiagCapture.Save(popup, root, dir, "hidden-threads", modal?.Overlay);
        DiagCapture.Save(popup, dialog.HiddenSection, dir, "hidden-threads-component", modal?.Overlay);
        CloseModal();
    }
}
