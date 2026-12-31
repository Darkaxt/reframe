using System.Windows;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed partial class AgentHistoryDialog
{
    const int PageLimit = 50;
    public sealed record Callbacks(
        Func<bool> IsCurrent,
        Func<string, string?, string?, bool, int, int, Task<(IReadOnlyList<AgentHistorySession> Sessions, string? Error)>> ListAsync,
        Action<string, string, Window, Func<bool>> Replay,
        Func<string, string, string, Task<(string? Text, string? Error)>> ReportAsync,
        Func<string, string, Task<(AgentHandoffPlan? Plan, string? Error)>> HandoffAsync,
        Func<int, int, Task<(AgentMessagesPage? Page, string? Error)>> MessagesAsync,
        Func<string, string, Task<string?>> ResumeAsync,
        Func<string?, bool, string?, Task<string?>> BranchAsync,
        Func<AgentHistorySession, string, bool, Task<string?>> ArchiveAsync);

    enum Mode { Sessions, Messages, Archived }
    sealed record Row(string Text, AgentHistorySession? Session = null, AgentReplayMessage? Message = null)
    {
        // WPF can derive the UI Automation name from the item rather than DisplayMemberPath.
        public override string ToString() => Text;
    }
    readonly Callbacks callbacks;
    readonly string conversation;
    readonly string? exactQuery;
    readonly string intent;
    readonly AgentHistoryGeneration freshness = new();
    Mode mode;
    int offset;
    bool hasNext;
    bool loading;
    bool mutating;
    string? handoffCommand;
    string? filter;
    string Scope => (scopeBox.SelectedItem as ComboBoxItem)?.Tag as string ?? "siblings";
    Row? Selection => list.SelectedItem as Row;
    bool Current => freshness.IsOpen && callbacks.IsCurrent();

    AgentHistoryDialog(Window owner, string label, string conversation, Callbacks callbacks, string intent, string? exactQuery, string? filter, string initialScope, bool archived)
    {
        this.callbacks = callbacks;
        this.conversation = conversation;
        this.intent = intent;
        this.exactQuery = exactQuery;
        this.filter = filter;
        mode = archived ? Mode.Archived : Mode.Sessions;
        BuildView(owner, label);
        scopeBox.SelectedIndex = initialScope switch { "current" => 1, "all" => 2, _ => 0 };
        queryBox.Text = filter ?? "";
        BindEvents();
    }

    public static void Show(Window owner, string label, string conversation, Callbacks callbacks,
        string intent = "/sessions", string? exactQuery = null, string? filter = null, string initialScope = "siblings", bool archived = false) =>
        new AgentHistoryDialog(owner, label, conversation, callbacks, intent, exactQuery, filter, initialScope, archived).dialog.ShowDialog();

    void BindEvents()
    {
        list.SelectionChanged += (_, _) => SelectRow();
        branchMessageBox.TextChanged += (_, _) => UpdateButtons();
        scopeBox.SelectionChanged += async (_, _) => await LoadAsync(mode == Mode.Archived ? mode : Mode.Sessions, 0);
        searchButton.Click += async (_, _) =>
        {
            filter = queryBox.Text.Trim();
            await LoadAsync(mode == Mode.Archived ? mode : Mode.Sessions, 0);
        };
        loadMessagesBtn.Click += async (_, _) => await LoadAsync(Mode.Messages, 0);
        archivedBtn.Click += async (_, _) => await LoadAsync(mode == Mode.Archived ? Mode.Sessions : Mode.Archived, 0);
        prevBtn.Click += async (_, _) => await LoadAsync(mode, offset - PageLimit);
        nextBtn.Click += async (_, _) => await LoadAsync(mode, offset + PageLimit);
        replayBtn.Click += (_, _) =>
        {
            if (!Ready(out var row)) return;
            var stamp = freshness.Advance();
            var scope = Scope;
            callbacks.Replay(row.Id, scope, dialog, () => Valid(stamp));
            UpdateButtons();
        };
        reportMdBtn.Click += async (_, _) => await ReportAsync("markdown");
        reportJsonBtn.Click += async (_, _) => await ReportAsync("json");
        resumeBtn.Click += async (_, _) => await ResumeAsync();
        branchBtn.Click += async (_, _) => await BranchAsync();
        archiveBtn.Click += async (_, _) => await ArchiveAsync();
        copyBtn.Click += (_, _) =>
        {
            if (Current && handoffCommand is { } command) Clipboard.SetText(command);
        };
        dialog.Closed += (_, _) => freshness.Close();
        dialog.Activated += (_, _) =>
        {
            if (!Current) Valid(freshness.Advance());
        };
        dialog.Loaded += async (_, _) =>
        {
            queryBox.Focus();
            await LoadAsync(mode, 0);
        };
    }

    bool Valid(long stamp)
    {
        if (!freshness.Accepts(stamp)) return false;
        if (Current) return true;
        detail.Text = "The original session disconnected or changed. Reopen history from the current session.";
        UpdateButtons();
        return false;
    }

    void SelectRow()
    {
        if (!loading) freshness.Advance();
        handoffCommand = null;
        if (!loading && Selection is { } row)
        {
            if (row.Message is { } message)
            {
                branchMessageBox.Text = message.Id;
                detail.Text = message.FormatFullReplayLine();
            }
            else if (row.Session is { } session)
                detail.Text = $"{session.Title ?? "Untitled session"}\n{session.Id}\n{session.RecordedCwd}\n{session.UpdatedAt}";
        }
        UpdateButtons();
    }

    bool Ready(out AgentHistorySession row)
    {
        row = (Selection?.Session)!;
        return Current && !loading && mode == Mode.Sessions && row is not null;
    }

    async Task LoadAsync(Mode nextMode, int nextOffset, string? notice = null)
    {
        if (mutating) return;
        var stamp = freshness.Advance();
        loading = true;
        list.Items.Clear();
        branchMessageBox.Clear();
        mode = nextMode;
        offset = Math.Max(0, nextOffset);
        hasNext = false;
        handoffCommand = null;
        UpdateButtons();
        if (!Valid(stamp)) return;
        var scope = Scope;
        detail.Text = "Loading history…";
        string? error;
        if (nextMode == Mode.Messages)
        {
            var (page, messageError) = await callbacks.MessagesAsync(offset, PageLimit);
            if (!Valid(stamp)) return;
            error = messageError;
            if (error is null && page is not null)
            {
                foreach (var m in page.Messages) list.Items.Add(new Row(m.DisplayLine(), Message: m));
                hasNext = page.Messages.Count == PageLimit && (page.Truncated || offset + page.Messages.Count < page.Total);
            }
        }
        else
        {
            var query = nextMode == Mode.Sessions ? exactQuery : null;
            var (rows, listError) = await callbacks.ListAsync(scope, query, filter, nextMode == Mode.Archived, offset, PageLimit);
            if (!Valid(stamp)) return;
            error = listError;
            if (error is null)
            {
                foreach (var s in rows) list.Items.Add(new Row(s.DisplayLine(), Session: s));
                hasNext = rows.Count == PageLimit;
            }
        }
        loading = false;
        detail.Text = error is not null ? $"Error: {error}" : list.Items.Count == 0 ? "No matching rows." : "Choose a row to continue.";
        if (notice is not null) detail.Text = notice + "\n" + detail.Text;
        UpdateButtons();
    }

    void UpdateButtons()
    {
        var connected = Current;
        var enabled = connected && !loading;
        scopeBox.IsEnabled = queryBox.IsEnabled = searchButton.IsEnabled = loadMessagesBtn.IsEnabled = archivedBtn.IsEnabled = connected && !mutating;
        list.IsEnabled = enabled;
        var selected = Selection?.Session;
        var session = enabled && mode == Mode.Sessions && selected is not null;
        replayBtn.IsEnabled = resumeBtn.IsEnabled = reportMdBtn.IsEnabled = reportJsonBtn.IsEnabled = session;
        archiveBtn.Content = mode == Mode.Archived ? "Restore" : "Archive";
        archiveBtn.IsEnabled = enabled && mode != Mode.Messages && selected is { SelectionToken.Length: > 0 } && selected.Id != conversation;
        archivedBtn.Content = mode == Mode.Archived ? "Active sessions" : "Archived sessions";
        branchBtn.IsEnabled = enabled && mode != Mode.Archived;
        prevBtn.IsEnabled = enabled && offset > 0;
        nextBtn.IsEnabled = enabled && hasNext;
        copyBtn.Visibility = enabled && handoffCommand is not null ? Visibility.Visible : Visibility.Collapsed;
        pageStatus.Text = loading ? "Loading…" : $"{mode} ({Scope}): {offset} skipped, {list.Items.Count} shown";
    }

    async Task ReportAsync(string format)
    {
        if (!Ready(out var row)) return;
        var stamp = freshness.Advance();
        detail.Text = "Generating report…";
        var (text, error) = await callbacks.ReportAsync(row.Id, Scope, format);
        if (Valid(stamp)) detail.Text = error is null ? text ?? "No report returned." : "Error: " + error;
    }

    async Task ResumeAsync()
    {
        if (!Ready(out var row)) return;
        var stamp = freshness.Advance();
        handoffCommand = null;
        UpdateButtons();
        detail.Text = "Checking handoff plan…";
        var (plan, error) = await callbacks.HandoffAsync(row.Id, Scope);
        if (!Valid(stamp)) return;
        if (error is not null || plan is null || plan.SessionId != row.Id)
        {
            detail.Text = "Error: " + (error ?? "No matching handoff plan returned.");
            return;
        }
        if (!plan.IsInPlace)
        {
            handoffCommand = plan.CopyablePowerShellCommand;
            detail.Text = plan.FormatInertHandoff();
            UpdateButtons();
            return;
        }
        await SwitchAsync(stamp, () => callbacks.ResumeAsync(row.Id, plan.RecordedCwd ?? row.RecordedCwd));
    }

    async Task BranchAsync()
    {
        if (!Current || loading || mode == Mode.Archived) return;
        var at = branchMessageBox.Text.Trim();
        var before = branchBeforeCheck.IsChecked == true;
        if ((at.Length != 0 && !Guid.TryParse(at, out _)) || (before && at.Length == 0))
        {
            detail.Text = "Enter a valid message UUID (required for Before).";
            return;
        }
        var name = branchNameBox.Text.Trim();
        await SwitchAsync(freshness.Advance(), () => callbacks.BranchAsync(at.Length == 0 ? null : at, before, name.Length == 0 ? null : name));
    }

    async Task SwitchAsync(long stamp, Func<Task<string?>> dispatch)
    {
        loading = mutating = true;
        UpdateButtons();
        var error = await dispatch();
        mutating = false;
        if (!freshness.Accepts(stamp)) return;
        if (error is null) { dialog.Close(); return; }
        loading = false;
        if (Valid(stamp)) detail.Text = "Switch failed: " + error;
        UpdateButtons();
    }

    async Task ArchiveAsync()
    {
        if (!Current || loading || mode == Mode.Messages || Selection?.Session is not { SelectionToken.Length: > 0 } row || row.Id == conversation) return;
        var stamp = freshness.Advance();
        var restore = mode == Mode.Archived;
        var scope = Scope;
        var verb = restore ? "Restore" : "Archive";
        var choice = MessageBox.Show(dialog, $"{verb} '{row.Title ?? row.Id}'?\n{row.Id}\nThis is reversible and does not change checkout ownership.",
            $"{verb} session", MessageBoxButton.YesNo, MessageBoxImage.Question, MessageBoxResult.No);
        if (choice != MessageBoxResult.Yes || !Valid(stamp)) return;
        loading = mutating = true;
        UpdateButtons();
        var error = await callbacks.ArchiveAsync(row, scope, restore);
        mutating = false;
        if (Valid(stamp)) await LoadAsync(mode, offset, error is null ? $"{verb} completed." : $"{verb} failed: {error}");
    }
}
