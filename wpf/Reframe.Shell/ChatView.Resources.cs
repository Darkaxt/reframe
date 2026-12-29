using System.Text;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Threading;

namespace Reframe.Shell;

public static class AgentResourceCompletion
{
    public const int MaxQueryUtf8Bytes = 1024;

    /// <summary>Extracts an active @resource query up to <paramref name="caretIndex"/> if preceded by start-of-text or whitespace.
    /// Guards caret at token start (before '@'). Returns the full token span for replacement, while querying up to the caret.
    /// Returns false if query exceeds <see cref="MaxQueryUtf8Bytes"/> UTF-8 bytes (never truncates for selection).</summary>
    public static bool TryExtractAtToken(string text, int caretIndex, out int tokenStart, out int tokenLength, out string query, out bool tooLong)
    {
        tokenStart = 0;
        tokenLength = 0;
        query = "";
        tooLong = false;
        if (string.IsNullOrEmpty(text) || caretIndex <= 0 || caretIndex > text.Length) return false;

        var start = caretIndex;
        while (start > 0 && !char.IsWhiteSpace(text[start - 1])) start--;
        if (start >= text.Length || text[start] != '@') return false;
        if (caretIndex <= start) return false;
        if (start > 0 && !char.IsWhiteSpace(text[start - 1])) return false;

        var end = caretIndex;
        while (end < text.Length && !char.IsWhiteSpace(text[end])) end++;
        var rawQuery = text[(start + 1)..caretIndex];
        if (Encoding.UTF8.GetByteCount(rawQuery) > MaxQueryUtf8Bytes)
        {
            tooLong = true;
            return false;
        }
        tokenStart = start;
        tokenLength = end - start;
        query = rawQuery;
        return true;
    }

    /// <summary>Replaces the exact @token range with <paramref name="insert"/> without sending.</summary>
    public static (string Text, int CaretIndex) ApplyInsertion(string text, int tokenStart, int tokenLength, string insert)
    {
        if (tokenStart < 0 || tokenLength < 0 || tokenStart + tokenLength > text.Length)
            return (text, Math.Clamp(tokenStart, 0, text.Length));
        var updated = string.Concat(text.AsSpan(0, tokenStart), insert, text.AsSpan(tokenStart + tokenLength));
        return (updated, tokenStart + insert.Length);
    }

    /// <summary>Verifies a freshly queried suggestion result still contains the exact selected resource on the same owner instance.</summary>
    public static bool MatchesFreshSelection(AgentResourceSuggestionsResult? fresh, int expectedInstance, AgentResourceSuggestion selected) =>
        fresh is { State: "ready" }
        && fresh.Instance == expectedInstance
        && fresh.Items.Any(i => i.Server == selected.Server && i.Uri == selected.Uri && i.Insert == selected.Insert);

    /// <summary>The line above the suggestions. The host always sends its general text, so an empty match is said here,
    /// first, where trimming a narrow popup cannot hide it.</summary>
    public static string Header(AgentResourceSuggestionsResult result)
    {
        if (result.State == "none")
            return string.IsNullOrWhiteSpace(result.Text)
                ? "No prepared MCP resources. Run /mcp prepare to load @server:uri suggestions."
                : result.Text.Trim();
        var ready = result.State == "ready";
        var summary = ready && result.Items.Count == 0 ? "no matching resources · " : "";
        summary += result.State == "changed" ? "MCP resources updated" : "MCP resources";
        if (result.Resources is { } count) summary += $" ({count})";
        if (result.NotOffered is > 0) summary += $" · {result.NotOffered} not offered";
        if (result.FailedServers.Count > 0) summary += $" · failed: {string.Join(", ", result.FailedServers)}";
        if (!ready && !string.IsNullOrWhiteSpace(result.Text)) summary += $" · {result.Text.Trim()}";
        return summary;
    }
}

sealed partial class ChatView
{
    readonly Func<string, CancellationToken, Task<AgentResourceSuggestionsResult?>>? suggestResources;
    readonly Func<string>? resourceSnapshot;
    Popup? resourcePopup;
    ListBox? resourceList;
    TextBlock? resourceHeader;
    CancellationTokenSource? resourceCts;
    DispatcherTimer? resourceDebounce;
    DispatcherTimer? resourceWatch;
    string? shownResourceSnapshot;
    int resourceGeneration;
    int lastResultInstance;
    bool resourceItemsReady;
    bool committingResource;
    ListBoxItem? pressedResourceRow;
    (int Start, int Length, int Caret, string Query, string Snapshot)? activeAtToken;

    void AttachResourceCompletion(TextBox input)
    {
        if (suggestResources is null) return;

        resourceHeader = new TextBlock
        {
            Style = S("Text12"),
            Foreground = B("mutedBrush"),
            Margin = new Thickness(8, 6, 8, 4),
            TextTrimming = TextTrimming.CharacterEllipsis,
        };
        AutomationProperties.SetAutomationId(resourceHeader, "MCP resource suggestions status");

        resourceList = new ListBox
        {
            MaxHeight = 220,
            BorderThickness = new Thickness(0),
            Background = Brushes.Transparent,
            Foreground = B("textBrush"),
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
            Focusable = false,
        };
        AutomationProperties.SetName(resourceList, "MCP resource suggestions");
        ScrollViewer.SetHorizontalScrollBarVisibility(resourceList, ScrollBarVisibility.Disabled);

        var panel = new StackPanel();
        panel.Children.Add(resourceHeader);
        panel.Children.Add(resourceList);

        var border = new Border
        {
            Background = B("surfaceBrush"),
            BorderBrush = B("border-strongBrush"),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(10),
            MinWidth = 320,
            MaxWidth = 680,
            Padding = new Thickness(4),
            Child = panel,
        };
        AutomationProperties.SetName(border, "MCP resource suggestions popup");

        resourcePopup = new Popup
        {
            PlacementTarget = input,
            Placement = PlacementMode.Top,
            StaysOpen = true,
            AllowsTransparency = true,
            Child = border,
        };
        // Another thread can change the model while the user only looks at the list. Runs only while the popup is open.
        resourceWatch = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(250) };
        resourceWatch.Tick += (_, _) =>
        {
            if (CurrentResourceSnapshot() != shownResourceSnapshot) DismissResourceSuggestions();
        };
        resourcePopup.Closed += (_, _) =>
        {
            resourceWatch.Stop();
            resourceItemsReady = false;
            pressedResourceRow = null;
            if (resourceList is not null) resourceList.Items.Clear();
        };

        resourceDebounce = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(60) };
        resourceDebounce.Tick += (_, _) =>
        {
            resourceDebounce.Stop();
            _ = FetchResourceSuggestionsAsync(input);
        };

        resourceList.PreviewMouseLeftButtonDown += (_, e) =>
        {
            var row = FindResourceRow(e.OriginalSource as DependencyObject, resourceList);
            pressedResourceRow = row;
            if (row is null) return;
            resourceList.SelectedItem = row;
            e.Handled = true;
        };
        resourceList.PreviewMouseLeftButtonUp += (_, e) =>
        {
            var pressed = pressedResourceRow;
            pressedResourceRow = null;
            var row = FindResourceRow(e.OriginalSource as DependencyObject, resourceList);
            if (row is null || !ReferenceEquals(row, pressed)) return;
            e.Handled = true;
            if (resourceItemsReady && !committingResource)
            {
                resourceList.SelectedItem = row;
                _ = CommitSelectedResourceAsync(input);
            }
            if (!input.IsKeyboardFocused) input.Focus();
        };
        resourceList.MouseLeave += (_, _) => pressedResourceRow = null;

        input.TextChanged += (_, _) => ScheduleResourceSuggestions(input);
        input.SelectionChanged += (_, _) => ScheduleResourceSuggestions(input);
        input.LostKeyboardFocus += (_, _) => DismissResourceSuggestions();
        Unloaded += (_, _) => DismissResourceSuggestions();
    }

    internal void DismissResourceSuggestions()
    {
        resourceGeneration++;
        resourceItemsReady = false;
        committingResource = false;
        pressedResourceRow = null;
        resourceDebounce?.Stop();
        if (resourceCts is not null)
        {
            try { resourceCts.Cancel(); } catch (ObjectDisposedException) { }
            resourceCts.Dispose();
            resourceCts = null;
        }
        activeAtToken = null;
        if (resourcePopup is not null) resourcePopup.IsOpen = false;
        if (resourceList is not null) resourceList.Items.Clear();
    }

    bool HandleResourceCompletionKey(TextBox input, KeyEventArgs e)
    {
        if (activeAtToken is null && resourcePopup is not { IsOpen: true }) return false;
        if (resourceList is null) return false;

        if (e.Key == Key.Escape)
        {
            DismissResourceSuggestions();
            e.Handled = true;
            return true;
        }
        if (resourcePopup is not { IsOpen: true })
        {
            // While a completion query is in flight, never let Tab/Enter accidentally send.
            if (e.Key == Key.Tab || (e.Key == Key.Enter && !Keyboard.Modifiers.HasFlag(ModifierKeys.Shift)))
            {
                e.Handled = true;
                return true;
            }
            return false;
        }
        // An informational popup has no choice to commit. Keep normal typing and submission.
        if (activeAtToken is null) return false;
        if (e.Key == Key.Down && Keyboard.Modifiers == ModifierKeys.None)
        {
            if (resourceItemsReady && resourceList.Items.Count > 0)
            {
                resourceList.SelectedIndex = (resourceList.SelectedIndex + 1) % resourceList.Items.Count;
                resourceList.ScrollIntoView(resourceList.SelectedItem);
            }
            e.Handled = true;
            return true;
        }
        if (e.Key == Key.Up && Keyboard.Modifiers == ModifierKeys.None)
        {
            if (resourceItemsReady && resourceList.Items.Count > 0)
            {
                resourceList.SelectedIndex = resourceList.SelectedIndex <= 0 ? resourceList.Items.Count - 1 : resourceList.SelectedIndex - 1;
                resourceList.ScrollIntoView(resourceList.SelectedItem);
            }
            e.Handled = true;
            return true;
        }
        if (e.Key == Key.Tab || (e.Key == Key.Enter && !Keyboard.Modifiers.HasFlag(ModifierKeys.Shift)))
        {
            e.Handled = true;
            if (resourceItemsReady && !committingResource && resourceList.SelectedItem is ListBoxItem)
                _ = CommitSelectedResourceAsync(input);
            return true;
        }
        return false;
    }

    async Task CommitSelectedResourceAsync(TextBox input)
    {
        if (suggestResources is null || committingResource || !resourceItemsReady
            || resourceList?.SelectedItem is not ListBoxItem { Tag: AgentResourceSuggestion item }
            || activeAtToken is not { } token
            || !input.IsEnabled || !input.IsLoaded)
            return;

        var expectedInstance = lastResultInstance;
        var generation = resourceGeneration;
        var originalText = input.Text;
        var originalCaret = input.CaretIndex;
        committingResource = true;

        if (resourceCts is not null)
        {
            try { resourceCts.Cancel(); } catch (ObjectDisposedException) { }
            resourceCts.Dispose();
        }
        var cts = new CancellationTokenSource();
        resourceCts = cts;

        AgentResourceSuggestionsResult? fresh;
        try { fresh = await suggestResources(token.Query, cts.Token); }
        catch (OperationCanceledException) { fresh = null; }

        if (generation != resourceGeneration || cts.IsCancellationRequested) return;
        committingResource = false;
        if (!input.IsEnabled || !input.IsLoaded)
        {
            DismissResourceSuggestions();
            return;
        }
        if (CurrentResourceSnapshot() != token.Snapshot
            || input.Text != originalText
            || input.CaretIndex != originalCaret
            || !AgentResourceCompletion.MatchesFreshSelection(fresh, expectedInstance, item))
        {
            DismissResourceSuggestions();
            return;
        }

        DismissResourceSuggestions();
        var (updated, caret) = AgentResourceCompletion.ApplyInsertion(originalText, token.Start, token.Length, item.Insert);
        input.Text = updated;
        input.CaretIndex = caret;
    }

    string CurrentResourceSnapshot() => $"{claudeSessionId}|{sessionStatus()}|{resourceSnapshot?.Invoke() ?? ""}";

    void ScheduleResourceSuggestions(TextBox input)
    {
        if (suggestResources is null || resourceDebounce is null) return;
        if (!input.IsEnabled || !input.IsLoaded)
        {
            DismissResourceSuggestions();
            return;
        }
        if (!AgentResourceCompletion.TryExtractAtToken(input.Text, input.CaretIndex, out var start, out var length, out var query, out var tooLong))
        {
            DismissResourceSuggestions();
            if (tooLong && resourceHeader is not null && resourcePopup is not null)
            {
                resourceHeader.Text = "Resource query is too long (max 1024 UTF-8 bytes).";
                OpenResourcePopup();
            }
            return;
        }

        var snapshot = CurrentResourceSnapshot();
        var caret = input.CaretIndex;
        if (activeAtToken is { } prev && prev.Start == start && prev.Length == length && prev.Caret == caret && prev.Query == query && prev.Snapshot == snapshot)
            return;

        // Immediately invalidate old selectable items so fast Enter/Tab can never insert a stale choice.
        resourceGeneration++;
        resourceItemsReady = false;
        committingResource = false;
        pressedResourceRow = null;
        if (resourceList is not null) resourceList.Items.Clear();
        if (resourceCts is not null)
        {
            try { resourceCts.Cancel(); } catch (ObjectDisposedException) { }
            resourceCts.Dispose();
            resourceCts = null;
        }
        activeAtToken = (start, length, caret, query, snapshot);
        resourceDebounce.Stop();
        resourceDebounce.Start();
    }

    async Task FetchResourceSuggestionsAsync(TextBox input)
    {
        if (suggestResources is null || resourcePopup is null || resourceList is null || resourceHeader is null) return;
        if (activeAtToken is not { } token || !input.IsEnabled || !input.IsLoaded) return;

        var generation = resourceGeneration;
        if (resourceCts is not null)
        {
            try { resourceCts.Cancel(); } catch (ObjectDisposedException) { }
            resourceCts.Dispose();
        }
        var cts = new CancellationTokenSource();
        resourceCts = cts;

        AgentResourceSuggestionsResult? result;
        try { result = await suggestResources(token.Query, cts.Token); }
        catch (OperationCanceledException) { return; }

        if (generation != resourceGeneration || cts.IsCancellationRequested || !input.IsEnabled || !input.IsLoaded) return;
        if (CurrentResourceSnapshot() != token.Snapshot
            || !AgentResourceCompletion.TryExtractAtToken(input.Text, input.CaretIndex, out var start, out var length, out var query, out _)
            || start != token.Start || length != token.Length || input.CaretIndex != token.Caret || query != token.Query)
        {
            DismissResourceSuggestions();
            return;
        }

        if (result is null)
        {
            DismissResourceSuggestions();
            return;
        }

        PopulateResourcePopup(result);
    }

    void PopulateResourcePopup(AgentResourceSuggestionsResult result)
    {
        if (resourcePopup is null || resourceList is null || resourceHeader is null) return;
        resourceList.Items.Clear();
        pressedResourceRow = null;
        lastResultInstance = result.Instance;

        // Without a choice the popup only informs, and Enter submits as usual.
        if (result.State != "ready" || result.Items.Count == 0) activeAtToken = null;
        resourceHeader.Text = AgentResourceCompletion.Header(result);
        if (result.State != "ready")
        {
            resourceItemsReady = false;
            OpenResourcePopup();
            return;
        }
        foreach (var item in result.Items)
        {
            var stack = new StackPanel { Margin = new Thickness(4, 2, 4, 2) };
            stack.Children.Add(new TextBlock
            {
                Text = item.Label,
                Style = S("Text13"),
                Foreground = B("textBrush"),
                TextTrimming = TextTrimming.CharacterEllipsis,
            });
            if (!string.IsNullOrWhiteSpace(item.Description))
            {
                stack.Children.Add(new TextBlock
                {
                    Text = item.Description,
                    Style = S("Text12"),
                    Foreground = B("mutedBrush"),
                    TextTrimming = TextTrimming.CharacterEllipsis,
                });
            }
            var row = new ListBoxItem { Content = stack, Tag = item, Focusable = false };
            var accessible = string.IsNullOrWhiteSpace(item.Description) ? item.Label : $"{item.Label} — {item.Description}";
            AutomationProperties.SetName(row, accessible);
            resourceList.Items.Add(row);
        }

        resourceItemsReady = resourceList.Items.Count > 0;
        if (resourceItemsReady) resourceList.SelectedIndex = 0;
        OpenResourcePopup();
    }

    void OpenResourcePopup()
    {
        if (resourcePopup is null) return;
        shownResourceSnapshot = CurrentResourceSnapshot();
        resourcePopup.IsOpen = true;
        resourceWatch?.Start();
    }

    static ListBoxItem? FindResourceRow(DependencyObject? source, DependencyObject boundary)
    {
        var current = source;
        while (current is not null && !ReferenceEquals(current, boundary))
        {
            if (current is ListBoxItem row) return row;
            current = current is Visual or System.Windows.Media.Media3D.Visual3D
                ? VisualTreeHelper.GetParent(current)
                : LogicalTreeHelper.GetParent(current);
        }
        return null;
    }
}
