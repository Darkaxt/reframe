using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using Reframe.Shell.Core;

namespace Reframe.Shell;

sealed class AgentReplayDialog
{
    readonly Window dialog;
    readonly string conversation;
    readonly Func<bool> current;
    readonly Func<string, string?, string?, int?, Task<(JsonObject? Result, string? Error)>> fetch;
    readonly TextBlock summary = Identify(new TextBlock { TextWrapping = TextWrapping.Wrap }, "Summary");
    readonly TextBlock status = Identify(new TextBlock { TextWrapping = TextWrapping.Wrap }, "Status");
    readonly ListBox steps = Identify(new ListBox { DisplayMemberPath = nameof(StepRow.Label) }, "Steps");
    readonly TextBox details = Identify(new TextBox { IsReadOnly = true, TextWrapping = TextWrapping.Wrap, VerticalScrollBarVisibility = ScrollBarVisibility.Auto }, "Detail");
    readonly Button older = Button("Previous page", "PreviousPage");
    readonly Button more = Button("Next page", "NextPage");
    readonly Button previousPart = Button("Previous fragment", "PreviousFragment");
    readonly Button nextPart = Button("Next fragment", "NextFragment");
    readonly AgentHistoryGeneration freshness = new();
    readonly Stack<string?> pages = new();
    readonly Stack<(string? Cursor, AgentReplayBoundary? Prior)> fragments = new();
    record StepRow(int Number, string Label)
    {
        // Match the visible row when WPF asks the item for its UI Automation name.
        public override string ToString() => Label;
    }
    string view = "recent";
    string? revision, pageCursor, nextPage, fragmentCursor, nextFragment;
    AgentReplayBoundary? fragment, prior;
    bool replacingRows, pageReady, detailReady;

    AgentReplayDialog(Window owner, string conversation, Func<bool> current,
        Func<string, string?, string?, int?, Task<(JsonObject? Result, string? Error)>> fetch)
    {
        this.conversation = conversation;
        this.current = current;
        this.fetch = fetch;
        dialog = Identify(new Window { Owner = owner, Title = "Read-only session replay", Width = 900, Height = 700,
            MinWidth = 570, MinHeight = 430, WindowStartupLocation = WindowStartupLocation.CenterOwner }, "Dialog");
        BuildView();
        BindEvents();
    }

    public static void Show(Window owner, string conversation, Func<bool> current,
        Func<string, string?, string?, int?, Task<(JsonObject? Result, string? Error)>> fetch) =>
        new AgentReplayDialog(owner, conversation, current, fetch).dialog.ShowDialog();

    void BuildView()
    {
        var root = new DockPanel { Margin = new Thickness(12) };
        var header = new StackPanel();
        header.Children.Add(new ScrollViewer { Content = summary, MaxHeight = 142,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto });
        var top = new WrapPanel();
        var recent = Button("Recent steps", "Recent");
        var all = Button("All steps", "All");
        var restart = Button("Reload timeline", "Reload");
        recent.Click += async (_, _) => await ChangeViewAsync("recent");
        all.Click += async (_, _) => await ChangeViewAsync("all");
        restart.Click += async (_, _) => { revision = null; await ChangeViewAsync(view); };
        foreach (var b in new[] { recent, all, older, more, restart }) top.Children.Add(b);
        header.Children.Add(top);
        DockPanel.SetDock(header, Dock.Top);
        root.Children.Add(header);
        var footer = new StackPanel();
        footer.Children.Add(status);
        var bottom = new WrapPanel();
        var close = Button("Close", "Close");
        close.IsCancel = true;
        foreach (var b in new[] { previousPart, nextPart, close }) bottom.Children.Add(b);
        footer.Children.Add(bottom);
        DockPanel.SetDock(footer, Dock.Bottom);
        root.Children.Add(footer);
        var split = new Grid();
        split.RowDefinitions.Add(new RowDefinition());
        split.RowDefinitions.Add(new RowDefinition());
        split.Children.Add(steps);
        split.Children.Add(details);
        Grid.SetRow(details, 1);
        root.Children.Add(split);
        dialog.Content = root;
        UpdateButtons();
    }

    void BindEvents()
    {
        dialog.Closed += (_, _) => freshness.Close();
        dialog.Loaded += async (_, _) => await LoadPageAsync(null);
        older.Click += async (_, _) => { if (pageReady && pages.Count > 0) await LoadPageAsync(pages.Pop()); };
        more.Click += async (_, _) =>
        {
            if (!pageReady || nextPage is not { } cursor) return;
            pages.Push(pageCursor);
            await LoadPageAsync(cursor);
        };
        steps.SelectionChanged += async (_, _) =>
        {
            if (replacingRows) return;
            ResetDetail();
            if (steps.SelectedItem is StepRow row) await LoadDetailAsync(row, null, null);
        };
        previousPart.Click += async (_, _) =>
        {
            if (!detailReady || steps.SelectedItem is not StepRow row || fragments.Count == 0) return;
            var entry = fragments.Pop();
            await LoadDetailAsync(row, entry.Cursor, entry.Prior);
        };
        nextPart.Click += async (_, _) =>
        {
            if (!detailReady || steps.SelectedItem is not StepRow row || nextFragment is not { } cursor) return;
            fragments.Push((fragmentCursor, prior));
            await LoadDetailAsync(row, cursor, fragment);
        };
    }

    async Task ChangeViewAsync(string nextView)
    {
        view = nextView;
        pages.Clear();
        await LoadPageAsync(null);
    }

    async Task LoadPageAsync(string? cursor)
    {
        var stamp = freshness.Advance();
        pageReady = false;
        steps.IsEnabled = false;
        replacingRows = true;
        steps.Items.Clear();
        replacingRows = false;
        ResetDetail();
        UpdateButtons();
        if (!Valid(stamp)) return;
        status.Text = "Loading timeline…";
        var (result, error) = await fetch(view, revision, cursor, null);
        if (!Valid(stamp) || !AcceptPage(result, error)) return;
        if (result!["steps"] is not JsonArray rows) { Fail("Missing timeline steps"); return; }
        foreach (var row in rows.OfType<JsonObject>())
            if ((int?)row["step"] is int step) steps.Items.Add(new StepRow(step, RowLabel(row, step)));
        pageCursor = cursor;
        nextPage = (string?)result["nextCursor"];
        summary.Text = SummaryText(result);
        status.Text = steps.Items.Count == 0 ? "No recorded steps." : "Select a step to read its recorded detail.";
        pageReady = steps.IsEnabled = true;
        UpdateButtons();
    }

    async Task LoadDetailAsync(StepRow row, string? cursor, AgentReplayBoundary? previous)
    {
        var stamp = freshness.Advance();
        detailReady = false;
        details.Clear();
        UpdateButtons();
        if (!Valid(stamp)) return;
        status.Text = $"Loading step {row.Number}…";
        var (result, error) = await fetch(view, revision, cursor, row.Number);
        if (!Valid(stamp) || !AcceptPage(result, error)) return;
        var part = AgentReplayFragment.Parse(result!["detail"]);
        if (part is null || !part.Follows(previous, row.Number)) { Fail("Invalid replay fragment sequence"); return; }
        fragment = part.Boundary;
        prior = previous;
        fragmentCursor = cursor;
        nextFragment = (string?)result["nextCursor"];
        if (!part.Complete && nextFragment is null) { Fail("Replay fragment ended without a continuation"); return; }
        details.Text = part.Text;
        status.Text = $"Step {part.Step} · {part.Field} · UTF-8 byte {part.Offset}"
            + (nextFragment is null ? " · End of step" : " · More detail available");
        detailReady = true;
        UpdateButtons();
    }

    bool AcceptPage(JsonObject? result, string? error)
    {
        if (error is not null || (string?)result?["kind"] != "replay"
            || (string?)result?["session"]?["id"] != conversation || (string?)result?["view"] != view
            || (string?)result?["revision"] is not { Length: > 0 } received || (revision is not null && revision != received))
        {
            Fail(error ?? "Replay identity or revision changed. Reload the timeline.");
            return false;
        }
        revision = received;
        return true;
    }

    void ResetDetail()
    {
        fragments.Clear();
        details.Clear();
        detailReady = false;
        fragment = prior = null;
        fragmentCursor = nextFragment = null;
        UpdateButtons();
    }

    bool Valid(long stamp)
    {
        if (!freshness.Accepts(stamp)) return false;
        if (current()) return true;
        Fail("The original session disconnected or changed.");
        return false;
    }

    void Fail(string error)
    {
        pageReady = detailReady = steps.IsEnabled = false;
        details.Clear();
        status.Text = "Error: " + error;
        UpdateButtons();
    }

    void UpdateButtons()
    {
        older.IsEnabled = pageReady && pages.Count > 0;
        more.IsEnabled = pageReady && nextPage is not null;
        previousPart.IsEnabled = detailReady && fragments.Count > 0;
        nextPart.IsEnabled = detailReady && nextFragment is not null;
    }

    static string Value(JsonNode? node) => node is JsonValue value
        ? value.TryGetValue<string>(out var text) ? text : value.ToString()
        : "unknown";

    static string SummaryText(JsonObject result)
    {
        var session = result["session"];
        var stats = result["summary"];
        return $"{Value(session?["title"])} · {Value(session?["id"])} · {Value(session?["provider"])}\n"
            + $"{Value(session?["recordedCwd"])} · {Value(session?["relation"])}\n"
            + $"{Value(session?["createdAt"])} → {Value(session?["updatedAt"])} · {Value(session?["messageCount"])} messages\n"
            + $"Steps: {Value(stats?["totalSteps"])} · user requests: {Value(stats?["userRequests"])} · tool calls: {Value(stats?["toolCalls"])}\n"
            + $"Duration (ms): {Value(stats?["durationMs"])} · retries: {Value(stats?["retryAttempts"])} · repeated: {Value(stats?["repeatedAttempts"])}\n"
            + AggregateText(stats as JsonObject);
    }

    static string AggregateText(JsonObject? stats)
    {
        var tools = (stats?["toolBreakdown"] as JsonArray)?.OfType<JsonObject>().ToArray() ?? [];
        var toolCount = (long?)stats?["toolCalls"];
        var breakdown = tools.Length == 0 ? (toolCount == 0 ? "none" : "unknown")
            : string.Join(", ", tools.Select(tool => $"{Value(tool["name"])}: {Value(tool["count"])}"));
        if ((bool?)stats?["toolBreakdownTruncated"] == true) breakdown += " (preview truncated)";
        else if (tools.Length > 0 && tools.Sum(tool => (long?)tool["count"] ?? 0) < toolCount)
            breakdown += " (some names unrecorded)";

        var files = Value(stats?["filesModifiedCount"]);
        if (stats?["filesModified"] is JsonArray { Count: > 0 } paths)
            files += " — " + string.Join(", ", paths.Select(Value));
        if ((bool?)stats?["filesModifiedTruncated"] == true) files += " (preview truncated)";
        return $"Tools: {breakdown}\nRecorded modified files: {files}";
    }

    static string RowLabel(JsonObject row, int number)
    {
        var files = row["filesModified"] is JsonArray arr ? string.Join(", ", arr.Select(Value)) : "unknown";
        if ((bool?)row["filesModifiedTruncated"] == true) files += " (truncated)";
        return $"{number} · {Value(row["kind"])} · {Value(row["toolName"] ?? row["role"])} · {Value(row["preview"])}\n"
            + $"Input: {Value(row["inputSummary"])} · Result: {Value(row["resultStatus"])} {Value(row["resultPreview"])}\n"
            + $"Duration (ms): {Value(row["durationMs"])} · Repeat: {Value(row["repeatedAttemptNumber"])} · Retry: {Value(row["retryType"])} "
            + $"{Value(row["attempt"])}/{Value(row["maxRetries"])} · Files: {files}";
    }

    static Button Button(string label, string id) => Identify(new Button { Content = label, Margin = new Thickness(3), Padding = new Thickness(8, 4, 8, 4) }, id);
    static T Identify<T>(T element, string id) where T : UIElement
    {
        AutomationProperties.SetAutomationId(element, "AgentReplay" + id);
        return element;
    }
}
