using Microsoft.Terminal.Wpf;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>
/// Feeds a TerminalControl from a host view. The control never spawns anything: its input and resizes go to the
/// session in the host, and the host's snapshot and output come back. Close only detaches the view. The output also
/// goes through <see cref="Modes"/>, which the control does not report (bracketed paste, mouse tracking).
/// </summary>
sealed class HostTerminalConnection : ITerminalConnection
{
    readonly HostView view;
    readonly TerminalControl control;
    /// <summary>Set by <see cref="Close"/>: the tile is going, and its native terminal may already be destroyed.</summary>
    volatile bool closed;

    public HostTerminalConnection(HostView view, TerminalControl control)
    {
        this.view = view;
        this.control = control;
        // A snapshot or output queued on the dispatcher can run after the tile was disposed (many threads opening and
        // closing at once): calling into a destroyed native terminal is an access violation that ends the process, so a
        // closed or unloaded control is left alone, and so is one whose terminal window is not built yet or was destroyed
        // (its HwndHost has no handle then).
        bool Gone() => closed || !control.IsLoaded || System.Windows.PresentationSource.FromVisual(control) is null
            || control.FindName("termContainer") is not System.Windows.Interop.HwndHost { Handle: var handle } || handle == IntPtr.Zero;
        view.Snapshot += (data, cols, rows) =>
        {
            // Output that came before the snapshot stays before it; what comes after goes in a batch after it.
            lock (batchGate) batch = null;
            control.Dispatcher.InvokeAsync(() => ApplySnapshotAsync(data, cols, rows), OutputPriority);
        };
        async Task ApplySnapshotAsync(string data, int cols, int rows)
        {
            size.Known((uint)rows, (uint)cols);
            if (Gone()) return;
            // As reframe's renderer does: a terminal of the snapshot's size, reset, then the repaint. The session is not
            // told that size: it has it, or was fitted to the tile since. All of it at once: output that waits behind the
            // snapshot ran before it when it was written after an await, and the reset wiped it.
            var pinned = Task.CompletedTask;
            Quietly(() => pinned = control.ResizeAsync((uint)rows, (uint)cols, CancellationToken.None));
            using (UiWatchdog.Enter("a terminal's snapshot")) Output("\u001bc" + data);
            // Back to the control's own size; that resize goes to the host. A hidden one (a single window's other
            // threads) keeps the snapshot's size: its stale size would shrink the session; it is fitted when shown. Only the
            // size it asked for before the host could take one goes out now, and the control takes it as well.
            if (size.Missed(Fit()) is { } missed)
            {
                var before = pinned;
                Quietly(() => pinned = Task.WhenAll(before, control.ResizeAsync(missed.Rows, missed.Columns, CancellationToken.None)));
                Send(missed);
            }
            // ResizeAsync sets its margin later.
            await pinned;
            if (!Gone()) Unpin(control);
        }
        // The output that comes while one batch waits for the UI thread joins it: one dispatch then, not one per chunk
        // (a busy thread, or every thread at once after a restart, queued thousands, and each scrolled the terminal).
        view.Data += data =>
        {
            System.Text.StringBuilder? queue = null;
            lock (batchGate)
            {
                if (batch is null) queue = batch = new System.Text.StringBuilder();
                batch.Append(data);
            }
            if (queue is null) return;
            UiWatchdog.OutputQueued();
            control.Dispatcher.InvokeAsync(() =>
            {
                UiWatchdog.OutputRan();
                string text;
                lock (batchGate)
                {
                    if (batch == queue) batch = null;
                    text = queue.ToString();
                }
                using var doing = UiWatchdog.Enter("terminal output");
                if (!Gone()) Output(text);
            }, OutputPriority);
        };
        view.Exit += code =>
        {
            lock (batchGate) batch = null;
            control.Dispatcher.InvokeAsync(() =>
            {
                if (!Gone()) Output($"\r\n[the session ended with {code}]\r\n");
            }, OutputPriority);
        };
    }

    /// <summary>Below Input: the user's keys and clicks go first, the terminals' output after them.</summary>
    const System.Windows.Threading.DispatcherPriority OutputPriority = System.Windows.Threading.DispatcherPriority.Background;

    readonly object batchGate = new();
    /// <summary>The output waiting for the UI thread, in one dispatch (null when none waits, or after a snapshot).</summary>
    System.Text.StringBuilder? batch;

    public TerminalModes Modes { get; } = new();

    /// <summary>
    /// ResizeAsync also sets a margin on the control's grid that keeps its terminal window at the size it resized to,
    /// and with AutoResize nothing takes it off again: a snapshot of a smaller terminal (the session last shown in a
    /// quarter tile) kept the terminal window that small in a whole tile, and the window's own resizes kept the session
    /// at that size. Without the margin the terminal window fills the control and fits the session to it.
    /// </summary>
    public static void Unpin(TerminalControl control)
    {
        if (control.FindName("terminalGrid") is System.Windows.FrameworkElement grid && grid.Margin != default)
            grid.Margin = default;
    }

    void Output(string data)
    {
        Modes.Feed(data);
        TerminalOutput?.Invoke(this, new TerminalOutputEventArgs(data));
    }

    public event EventHandler<TerminalOutputEventArgs>? TerminalOutput;

    public void Start() => _ = view.OpenAsync();

    /// <summary>What the control types (keys, its own mouse reports).</summary>
    public void WriteInput(string data) => Send(data);

    /// <summary>Text pasted, as xterm's paste sends it (CR line breaks, bracketed while the program asked for it).</summary>
    public void Paste(string text)
    {
        if (text.Length > 0) Send(PasteText.Prepare(text, Modes.BracketedPaste));
    }

    /// <summary>The user's input; it waits while Reframe types a message of its own into the thread, and Reframe's
    /// messages wait while the user writes (<see cref="InputGuard"/>).</summary>
    void Send(string data)
    {
        InputGuard.NoteUser(view.SessionId, data);
        if (!InputGuard.Defer(view.SessionId, () => view.InputAsync(data))) _ = view.InputAsync(data);
    }

    /// <summary><see cref="Paste"/>, done once the host has the text (after Reframe's own message, when it waited for it).</summary>
    public Task PasteAsync(string text) => text.Length > 0 ? SendAsync(PasteText.Prepare(text, Modes.BracketedPaste)) : Task.CompletedTask;

    /// <summary><see cref="WriteInput"/>, done once the host has it.</summary>
    public Task WriteInputAsync(string data) => SendAsync(data);

    Task SendAsync(string data)
    {
        InputGuard.NoteUser(view.SessionId, data);
        var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        async Task Write()
        {
            try
            {
                await view.InputAsync(data);
                // A write that failed closed the connection (HostConnection swallows it): not reported as written.
                if (!view.Connected) throw new System.IO.IOException("the pty host connection closed while the input was written");
                done.TrySetResult();
            }
            catch (Exception e)
            {
                done.TrySetException(e);
            }
        }
        if (!InputGuard.Defer(view.SessionId, Write)) _ = Write();
        return done.Task;
    }

    readonly FittedSize size = new();

    /// <summary>The size to the session, unless it is the one sent last (a refit of an unchanged tile).</summary>
    public void Resize(uint rows, uint columns) => Send(size.Offer(rows, columns));

    void Send((uint Rows, uint Columns)? changed)
    {
        if (changed is { } to) _ = view.ResizeAsync((int)to.Columns, (int)to.Rows);
    }

    bool fitQueued;
    /// <summary>What to change in the control right before the queued fit (its font).</summary>
    Action? beforeFit;

    /// <summary>
    /// Fits the control to its tile once the layout has settled, one fit however often it is asked for. With
    /// <paramref name="change"/> (the font) the sizes passed on the way, the layout's own included, are held: the session
    /// gets the size it ends with, once, and only when that changed. No output comes in between (<see cref="OutputPriority"/>
    /// is lower). A control hidden again by then is left as it is.
    /// </summary>
    public void FitSoon(Action? change = null)
    {
        if (change is not null)
        {
            beforeFit = change;
            size.Hold();
        }
        if (fitQueued) return;
        fitQueued = true;
        control.Dispatcher.InvokeAsync(() =>
        {
            fitQueued = false;
            var before = beforeFit;
            beforeFit = null;
            var fitted = false;
            try
            {
                if (control.IsVisible) before?.Invoke();
                fitted = Fit();
            }
            finally
            {
                if (before is not null) Send(size.Release(fitted));
            }
        }, System.Windows.Threading.DispatcherPriority.Loaded);
    }

    /// <summary>Changes the control without its session hearing of the sizes it passes through.</summary>
    public void Quietly(Action change) => size.Ignore(change);

    /// <summary>Fits the control to its tile beside its scrollbar, when it is shown there.</summary>
    bool Fit()
    {
        if (!control.IsVisible || control.RenderSize.Width < 1 || control.RenderSize.Height < 1) return false;
        Unpin(control);
        // The scrollbar's columns are not the terminal's: what the session writes there would be hidden under it.
        var bar = control.FindName("scrollbar") is System.Windows.FrameworkElement { ActualWidth: var taken } ? taken : 0;
        control.TriggerResize(new System.Windows.Size(Math.Max(1, control.RenderSize.Width - bar), control.RenderSize.Height));
        return true;
    }

    public void Close()
    {
        closed = true;
        view.Close();
    }
}
