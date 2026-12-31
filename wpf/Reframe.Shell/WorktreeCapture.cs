// --diag-capture only: drives the real worktree exit and editor dialogs with synthetic data (#402 T10/T11/T17/T19).
// Nothing here has a session, checkout, host or provider, and no editor is launched.
using System.Diagnostics;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Automation.Provider;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;
using Reframe.Shell.Core;

namespace Reframe.Shell;

static class WorktreeCapture
{
    const string ExitId = "AgentWorktreeExitDialog", IdeId = "AgentIdeDialog";
    const string KeepId = "WorktreeExitKeepButton", RemoveId = "WorktreeExitRemoveButton", CancelId = "WorktreeExitCancelButton";
    const string Checkout = @"C:\capture-project\.openclaude\worktrees\feat-402";
    const string Enter = "\r", Escape = "\u001b"; // as AccessKeyManager names the IsDefault and IsCancel keys

    internal static void Run(string dir)
    {
        // The dialogs need an owner that has been shown; the capture's main window never is.
        var owner = new Window
        {
            Title = "Reframe Shell capture owner", Left = 0, Top = 0, Width = 1000, Height = 700,
            WindowStyle = WindowStyle.None, ShowActivated = false, ShowInTaskbar = false,
        };
        owner.Show();
        try
        {
            CheckExit(owner, dir);
            CheckIde(owner, dir);
            CheckHistoryOrdering(owner, dir);
        }
        finally { owner.Close(); }
    }

    static void CheckExit(Window owner, string dir)
    {
        var dirty = Preview("""
            "state":"changed","canRemove":true,"discardRequired":true,"files":2,"ignored":1,"commits":3
            """);
        var clean = Preview("""
            "state":"clean","canRemove":true,"discardRequired":false,"files":0,"ignored":0,"commits":0
            """);
        var unsafeRemove = Preview("""
            "state":"unknown","canRemove":false,"discardRequired":true,"reason":"Another conversation made this worktree"
            """);

        // Each round opens the dialog again, so it also proves that an earlier choice (Remove included) does not stick.
        void Round(string name, AgentWorktreeExitPreview preview, AgentWorktreeExitChoice expected, Action<Window> act, string? png = null)
        {
            var choice = Drive(owner, ExitId, KeepId, () => AgentWorktreeExitDialog.Show(owner, "Capture thread", preview), dialog =>
            {
                Button keep = Find<Button>(dialog, KeepId), remove = Find<Button>(dialog, RemoveId), cancel = Find<Button>(dialog, CancelId);
                Require(keep.IsDefault && !remove.IsDefault && !cancel.IsDefault && cancel.IsCancel, $"{name}: Keep is not the only default");
                Require(remove.IsEnabled == preview.CanRemove, $"{name}: Remove is enabled against the preview");
                Require(keep.IsEnabled && cancel.IsEnabled, $"{name}: Keep or Cancel is unavailable");
                Require(Find<TextBlock>(dialog, "WorktreeExitSummaryText").Text == preview.FormatSummary(), $"{name}: wrong summary");
                var warning = Find<TextBlock>(dialog, "WorktreeExitRemoveWarning");
                Require(warning.Text.Contains(preview.RemoveWarning(), StringComparison.Ordinal), $"{name}: wrong loss warning");
                Require(warning.ActualHeight > 0 && warning.TranslatePoint(new Point(0, warning.ActualHeight), dialog).Y
                    <= keep.TranslatePoint(new Point(), dialog).Y, $"{name}: the loss warning is cut off by the buttons");
                if (png is not null) Save(dialog, dir, png);
                act(dialog);
            });
            Require(choice == expected, $"{name}: returned {choice}, expected {expected}");
        }

        Round("dirty, Enter", dirty, AgentWorktreeExitChoice.Keep, d => Press(d, Enter), "agent-worktree-exit-dirty");
        Round("dirty, Remove", dirty, AgentWorktreeExitChoice.Remove, d => Invoke(Find<Button>(d, RemoveId)));
        Round("dirty, Escape after Remove", dirty, AgentWorktreeExitChoice.Cancel, d => Press(d, Escape));
        Round("dirty, Cancel", dirty, AgentWorktreeExitChoice.Cancel, d => Invoke(Find<Button>(d, CancelId)));
        Round("clean, closed", clean, AgentWorktreeExitChoice.Cancel, d => d.Close(), "agent-worktree-exit-clean");
        Round("unsafe, disabled Remove", unsafeRemove, AgentWorktreeExitChoice.Cancel, d =>
        {
            var refused = false;
            try { Invoke(Find<Button>(d, RemoveId)); }
            catch (ElementNotEnabledException) { refused = true; }
            Require(refused && d.IsVisible, "unsafe: the disabled Remove accepted an action");
            Press(d, Escape);
        }, "agent-worktree-exit-unsafe");
        Round("unsafe, Enter", unsafeRemove, AgentWorktreeExitChoice.Keep, d => Press(d, Enter));
    }

    static void CheckIde(Window owner, string dir)
    {
        IdeEditorChoice[] editors =
        [
            new("Fixture Editor", @"C:\capture-editors\first.exe"),
            new("Second Fixture Editor", @"C:\capture-editors\second.exe"),
        ];
        (IdeEditorChoice? Choice, string? Message) Pick(Action<Window, ListBox> act) =>
            Drive(owner, IdeId, "AgentIdeEditorList", () => AgentIdeDialog.PickEditor(owner, "Capture thread", Checkout, editors), dialog =>
            {
                var list = Find<ListBox>(dialog, "AgentIdeEditorList");
                Require(Find<TextBlock>(dialog, "AgentIdeTargetPath").Text.Contains(Checkout, StringComparison.Ordinal), "editor: wrong checkout shown");
                Require(list.Items.Count == editors.Length && list.SelectedIndex == 0, "editor: wrong list or initial selection");
                act(dialog, list);
            });

        var picked = Pick((dialog, list) =>
        {
            list.SelectedIndex = 1;
            list.UpdateLayout();
            Save(dialog, dir, "agent-ide-picker");
            Press(dialog, Enter);
        });
        Require(picked.Choice == editors[1] && picked.Message is null, "editor: the selected editor was not returned");
        var cancelled = Pick((dialog, _) => Press(dialog, Escape));
        Require(cancelled.Choice is null && cancelled.Message == "Editor launch cancelled.", "editor: Escape still chose an editor");
        var none = AgentIdeDialog.PickEditor(owner, "Capture thread", Checkout, []);
        Require(none.Choice is null && none.Message?.Contains(Checkout, StringComparison.Ordinal) == true, "editor: no manual path without an editor");
    }

    static void CheckHistoryOrdering(Window owner, string dir)
    {
        const string current = "01000000-0000-0000-0000-000000000001";
        const string message = "02000000-0000-0000-0000-000000000002";
        const string late = "03000000-0000-0000-0000-000000000003";
        const string latest = "04000000-0000-0000-0000-000000000004";
        static AgentHistorySession Row(string id) => new(id, "fixture", Checkout, "current", null, null, null, null, 1, null);
        var older = new TaskCompletionSource<(IReadOnlyList<AgentHistorySession>, string?)>();
        var newer = new TaskCompletionSource<(IReadOnlyList<AgentHistorySession>, string?)>();
        var handoff = new TaskCompletionSource<(AgentHandoffPlan?, string?)>();
        var connected = true;
        var switches = 0;
        var callbacks = new AgentHistoryDialog.Callbacks(
            () => connected,
            (scope, _, _, _, _, _) => scope switch
            {
                "current" => older.Task,
                "all" => newer.Task,
                _ => Task.FromResult<(IReadOnlyList<AgentHistorySession>, string?)>(([Row(late)], null)),
            },
            (_, _, _, _) => throw new InvalidOperationException("Unexpected replay"),
            (_, _, _) => throw new InvalidOperationException("Unexpected report"),
            (_, _) => handoff.Task,
            (_, _) => Task.FromResult<(AgentMessagesPage?, string?)>((new AgentMessagesPage([new(message, "user", "fixture", "fixture")], 1, 0, 50, false), null)),
            (_, _) => { switches++; return Task.FromResult<string?>(null); },
            (_, _, _) => throw new InvalidOperationException("Unexpected branch"),
            (_, _, _) => throw new InvalidOperationException("Unexpected archive"));
        Drive(owner, "AgentHistoryDialog", "AgentHistoryQueryBox", () =>
        {
            AgentHistoryDialog.Show(owner, "Capture thread", current, callbacks);
            return true;
        }, d =>
        {
            void Flush() => d.Dispatcher.Invoke(() => { }, DispatcherPriority.Background);
            var list = Find<ListBox>(d, "AgentHistoryList");
            var scope = Find<ComboBox>(d, "AgentHistoryScopeCombo");
            var resume = Find<Button>(d, "AgentHistoryResumeButton");
            Find<Button>(d, "AgentHistoryLoadMessagesButton").RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            list.SelectedIndex = 0;
            Require(Find<TextBox>(d, "AgentHistoryBranchMessageBox").Text == message && !resume.IsEnabled,
                "history: a message row became resumable");
            scope.SelectedIndex = 1;
            Require(list.Items.Count == 0 && !resume.IsEnabled, "history: stale rows survived the scope change");
            scope.SelectedIndex = 2;
            newer.SetResult(([Row(latest)], null));
            Flush();
            list.SelectedIndex = 0;
            older.SetResult(([Row(late)], null));
            Flush();
            var detail = Find<TextBox>(d, "AgentHistoryDetailBox");
            Require(detail.Text.Contains(latest, StringComparison.Ordinal) && resume.IsEnabled,
                "history: reversed reply displaced the displayed row");
            Save(d, dir, "agent-history-selection");
            resume.RaiseEvent(new RoutedEventArgs(Button.ClickEvent));
            connected = false;
            handoff.SetResult((new AgentHandoffPlan("inPlace", latest, Checkout, null, null, false), null));
            Flush();
            Require(switches == 0 && !resume.IsEnabled && detail.Text.Contains("disconnected", StringComparison.Ordinal),
                "history: a delayed handoff survived disconnection");
            d.Close();
        });
    }

    static AgentWorktreeExitPreview Preview(string fields) => AgentWorktreeExitPreview.FromJson(JsonNode.Parse(
        $$"""{"active":true,"name":"feat-402","branch":"worktree-feat-402","backgroundCommands":0,{{fields}}}"""))!
        with { Path = Checkout, ReturnTo = @"C:\capture-project" };

    /// <summary>Runs a modal dialog of the synthetic <paramref name="owner"/> and acts on it from its own message loop
    /// once it has focused <paramref name="focusId"/>. A dialog with another id, one that never gets ready, or one that
    /// stays open after the action is closed and fails the capture instead of blocking it.</summary>
    static T Drive<T>(Window owner, string dialogId, string focusId, Func<T> show, Action<Window> act)
    {
        Exception? failure = null;
        var acted = false;
        var watch = Stopwatch.StartNew();
        var timer = new DispatcherTimer(DispatcherPriority.ApplicationIdle) { Interval = TimeSpan.FromMilliseconds(20) };
        timer.Tick += (_, _) =>
        {
            // By owner, not by id: a renamed dialog must fail here, not block until the script's deadline.
            if (owner.OwnedWindows.Count == 0) return;
            var dialog = owner.OwnedWindows[0];
            try
            {
                if (AutomationProperties.GetAutomationId(dialog) is var id && id != dialogId)
                    throw new InvalidOperationException($"opened '{id}', expected {dialogId}.");
                if (watch.Elapsed > TimeSpan.FromSeconds(15))
                    throw new InvalidOperationException(acted ? $"{dialogId} stayed open after its action." : $"{dialogId} did not focus {focusId}.");
                if (acted || !dialog.IsVisible || !Focused(dialog, Find<FrameworkElement>(dialog, focusId))) return;
                acted = true;
                act(dialog);
            }
            catch (Exception error)
            {
                failure ??= error;
                timer.Stop();
                dialog.Close();
            }
        };
        timer.Start();
        T result;
        try { result = show(); }
        finally { timer.Stop(); }
        if (failure is not null) throw new InvalidOperationException($"Dialog check failed: {failure.Message}", failure);
        Require(acted, $"{dialogId} closed before it was ready");
        Require(owner.OwnedWindows.Count == 0, $"{dialogId} is still open");
        return result;
    }

    static bool Focused(Window dialog, FrameworkElement expected) =>
        FocusManager.GetFocusedElement(dialog) is Visual focused && (ReferenceEquals(focused, expected) || expected.IsAncestorOf(focused));

    static T Find<T>(DependencyObject parent, string id) where T : FrameworkElement =>
        Descendants(parent).OfType<T>().SingleOrDefault(e => AutomationProperties.GetAutomationId(e) == id)
        ?? throw new InvalidOperationException($"Missing control {id}.");

    static IEnumerable<DependencyObject> Descendants(DependencyObject parent) =>
        LogicalTreeHelper.GetChildren(parent).OfType<DependencyObject>().SelectMany(c => Descendants(c).Prepend(c));

    /// <summary>The window's registered default or cancel button, as WPF resolves an unhandled Enter or Escape. It does
    /// not send a physical key, so it needs no foreground window.</summary>
    static void Press(Window dialog, string key) => AccessKeyManager.ProcessKey(PresentationSource.FromVisual(dialog), key, false);

    static void Invoke(Button button) =>
        ((IInvokeProvider)UIElementAutomationPeer.CreatePeerForElement(button).GetPattern(PatternInterface.Invoke)!).Invoke();

    /// <summary>The dialog's client area (WPF does not draw the title bar).</summary>
    static void Save(Window dialog, string dir, string state)
    {
        dialog.UpdateLayout();
        if (VisualTreeHelper.GetChildrenCount(dialog) == 0 || VisualTreeHelper.GetChild(dialog, 0) is not FrameworkElement { ActualWidth: > 0, ActualHeight: > 0 } client)
            throw new InvalidOperationException($"{state} has nothing to render.");
        DiagCapture.SaveElement(client, dir, state);
    }

    static void Require(bool condition, string message)
    {
        if (!condition) throw new InvalidOperationException(message);
    }
}
