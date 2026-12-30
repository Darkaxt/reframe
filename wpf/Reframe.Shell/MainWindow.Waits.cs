using System.Windows.Interop;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>What the threads wait for (docs/monitor-spec.md), in the list's rows; and the pictures of it in every place.</summary>
public partial class MainWindow
{
    /// <summary>The thread of the row waits for work that lets it go on ("Waiting for …, since 14:05"), or null.</summary>
    string? WaitOfRow(ChatRow chat) => ThreadOf(chat) is { } id ? shell.WaitOf(id)?.Line(DateTimeOffset.Now) : null;

    // ---------- diagnostics ----------

    static ScheduledTask CapturedWait(string sessionId, string what) => ScheduledTasks.FromFields(new Dictionary<string, object>
    {
        ["id"] = $"wait-{sessionId}", ["name"] = $"Waiting for {what}", ["prompt"] = "Merge it when it has passed.", ["rrule"] = "FREQ=MINUTELY;INTERVAL=5", ["target_thread_id"] = sessionId,
        ["wait_for"] = "github-run:acme/shop#1", ["wait_what"] = what, ["created_at"] = DateTimeOffset.Now.AddMinutes(-12).ToUnixTimeMilliseconds(),
    })!;

    static ScheduledTask CapturedOneTime(string sessionId, string name) => ScheduledTasks.FromFields(new Dictionary<string, object>
    {
        ["id"] = $"once-{sessionId}", ["name"] = name, ["prompt"] = "Look again.", ["target_thread_id"] = sessionId, ["created_at"] = DateTimeOffset.Now.ToUnixTimeMilliseconds(),
        ["rrule"] = $"FREQ=DAILY;BYHOUR={DateTime.Now.AddMinutes(30).Hour};BYMINUTE={DateTime.Now.AddMinutes(30).Minute};COUNT=1",
    })!;

    async Task CaptureTasksAsync(params ScheduledTask[] captured)
    {
        shell.SetCapturedTasks(captured);
        await RefreshAsync();
        await DiagCapture.SettleAsync(Dispatcher, 400);
    }

    /// <summary>--diag-capture sessions: a wait of a thread that is ready, works, asks something and has ended, one with a pause, and a one-time
    /// task: in the rows, the tiles, the chat view, the row's menu, the tasks list and a closed project.</summary>
    async Task CaptureWaitsAsync(HwndSource popup, string dir)
    {
        const string Idle = "vs-checkout-fix", Busy = "vs-rate-limiter", Asks = "vs-db-migration", Ended = "vs-release-notes";
        const string Run = "the GitHub run \"CI\" of acme/shop";
        string[] all = [Idle, Busy, Asks, Ended];
        if (!all.All(state.Sessions.ContainsKey)) return;
        // The error of its last turn comes first in the line; without it the whole text is seen.
        shell.Fixture!.TurnFailures.Remove(Idle, out var error);
        foreach (var (name, paused, captured) in new (string, bool, ScheduledTask[])[]
        {
            ("waiting", false, [CapturedWait(Idle, Run), CapturedWait(Busy, Run), CapturedWait(Asks, "the checks of pull request #12 of acme/shop"), CapturedWait(Ended, "the gate job 1f0c22ab (rust)")]),
            ("waiting-paused", true, [CapturedWait(Idle, Run), CapturedWait(Ended, Run)]),
            ("one-time", false, [CapturedOneTime(Idle, "look at the build")]),
        })
        {
            await CaptureTasksAsync(captured);
            if (paused) await CapturePauseAsync(new Dictionary<string, PauseState?> { [Idle] = PauseState.Paused, [Ended] = PauseState.Paused });
            DiagCapture.Save(popup, root, dir, $"main-{name}");
            DiagCapture.Save(popup, tiles[Idle].Head, dir, $"tile-{name}");
            foreach (var id in all) await SaveRowAsync(popup, dir, $"sidebar-row-{name}-{StatusOf(id)}", LabelOf(id));
            // The other threads stand below the first one meanwhile, for the strip of threads at work.
            string[] below = [Busy, Ended];
            foreach (var id in below) state.Sessions[id].OpenedBy = Idle;
            foreach (var tile in tiles.Values) tile.SetChat?.Invoke(true);
            await DiagCapture.SettleAsync(Dispatcher, 400);
            DiagCapture.Save(popup, root, dir, $"chat-{name}");
            // With room for the whole card and every row of the strip.
            ToggleZoom(Idle);
            await DiagCapture.SettleAsync(Dispatcher, 800);
            DiagCapture.Save(popup, root, dir, $"chat-{name}-full");
            ToggleZoom(Idle);
            await DiagCapture.SettleAsync(Dispatcher, 400);
            foreach (var tile in tiles.Values) tile.SetChat?.Invoke(false);
            foreach (var id in below) state.Sessions[id].OpenedBy = null;
            if (paused) await CapturePauseAsync(new Dictionary<string, PauseState?> { [Idle] = null, [Ended] = null });
            TasksDialog.Capture(shell, dir, $"tasks-{name}");
        }
        if (error is not null) shell.Fixture.TurnFailures[Idle] = error;
        await CaptureTasksAsync(CapturedWait(Idle, Run));
        if (sidebar.ChatOf(LabelOf(Idle)) is { } chat)
        {
            var menu = BuildMenu(ListMenuOf(chat), null, null);
            menu.Placement = System.Windows.Controls.Primitives.PlacementMode.Absolute;
            (menu.HorizontalOffset, menu.VerticalOffset, menu.IsOpen) = (300, 100, true);
            await DiagCapture.SettleAsync(Dispatcher, 300);
            DiagCapture.SaveElement(menu, dir, "menu-list-waiting");
            menu.IsOpen = false;
        }
        // A closed project shows the most urgent status of its threads: here only one that waits.
        if (expanded is { } open)
        {
            string[] had = [.. open];
            var statuses = shell.Fixture.Statuses;
            var own = all.ToDictionary(id => id, id => statuses[id]);
            foreach (var id in all.Skip(1)) statuses[id] = "ended";
            open.Clear();
            await RefreshAsync();
            await DiagCapture.SettleAsync(Dispatcher, 400);
            DiagCapture.Save(popup, sidebar, dir, "sidebar-waiting-closed-project");
            foreach (var (id, status) in own) statuses[id] = status;
            open.UnionWith(had);
        }
        await CaptureTasksAsync();
    }

    /// <summary>--diag-capture tabs: threads that wait in the strip of collapsed ones, one alone and a group.</summary>
    async Task CaptureDockWaitsAsync(HwndSource popup, string dir)
    {
        Act(new LayoutAction.TileCollapse("vt-ios-crash"));
        Act(new LayoutAction.GroupCollapse("visual-backend"));
        await CaptureTasksAsync([.. state.Sessions.Keys.Select(id => CapturedWait(id, "the GitHub run \"CI\" of acme/shop"))]);
        await DiagCapture.SettleAsync(Dispatcher, 400);
        DiagCapture.Save(popup, dockStrip, dir, "dock-strip-waiting");
        DiagCapture.Save(popup, root, dir, "tile-waiting-full");
        Act(new LayoutAction.GroupExpand("visual-backend"));
        Act(new LayoutAction.TileExpand("vt-ios-crash"));
        await CaptureTasksAsync();
    }
}
