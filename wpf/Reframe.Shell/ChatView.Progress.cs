using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;
using Reframe.Shell.Core;

namespace Reframe.Shell;

/// <summary>How far the thread is: the GitHub stage it works on, in one line under the title (its state, how many criteria are
/// met, what comes next) and at the top of the column at the right, with the agent's own checklist below it.</summary>
sealed partial class ChatView
{
    readonly Button progress = new() { Style = S("BareButton"), Visibility = Visibility.Collapsed, Margin = new Thickness(16, 2, 14, 4) };
    string progressShown = "";
    Popup? stageDetail;
    Grid? progressBar;

    /// <summary>A finished stage takes no line: the tile's header still says it.</summary>
    internal static bool ShowsProgress(ThreadStage stage) => stage.Phase != StagePhase.Done;

    void ShowProgress()
    {
        if (thread.Stage() is not { } stage || !ShowsProgress(stage))
        {
            progress.Visibility = Visibility.Collapsed;
            progressShown = "";
            return;
        }
        var stale = stage.Stale(DateTimeOffset.UtcNow);
        var look = string.Join('\u0001', stage.Title, stage.Word, stage.Count, stage.Next, stage.WaitingFor, stale);
        progress.Visibility = Visibility.Visible;
        if (look == progressShown) return;
        progressShown = look;

        var word = Text($"{stage.Icon} {stage.Word}", "textBrush");
        word.FontWeight = FontWeights.SemiBold;
        var name = Text(stage.Title, "textBrush");
        name.Margin = new Thickness(10, 0, 0, 0);
        name.MaxWidth = 300;
        // A stage that waits says for what; any other says what comes next.
        var then = Text(stale ?? (stage.WaitingFor is { Length: > 0 } wait ? "Waiting for " + wait : stage.Next is { Length: > 0 } next ? "Next: " + next : ""));
        then.Margin = new Thickness(14, 0, 0, 0);
        // The state and the count take their space first; the title, then what comes next, are cut to what is left.
        var row = new DockPanel { Children = { word } };
        progressBar = null;
        if (stage.Count is { } count)
        {
            progressBar = Bar(stage.Met, stage.Criteria.Count);
            (progressBar.Width, progressBar.Margin) = (96, new Thickness(0, 1, 8, 0));
            var share = new StackPanel { Orientation = Orientation.Horizontal, Margin = new Thickness(14, 0, 0, 0), Children = { progressBar, Text(count, "textBrush") } };
            DockPanel.SetDock(share, Dock.Right);
            row.Children.Add(share);
        }
        row.Children.Add(name);
        row.Children.Add(then);
        FitProgress();
        progress.Content = new Border { BorderBrush = B("borderBrush"), BorderThickness = new Thickness(0, 0, 0, 1), Padding = new Thickness(0, 3, 0, 7), Child = row };
        progress.ToolTip = "Click for the stage's criteria";
        AutomationProperties.SetName(progress, Said(stage));
    }

    /// <summary>In a narrow tile the bar goes: the count beside it says the same.</summary>
    void FitProgress()
    {
        if (progressBar is { } bar) bar.Visibility = progress.ActualWidth is > 0 and < 460 ? Visibility.Collapsed : Visibility.Visible;
    }

    static string Said(ThreadStage stage) => $"Stage {stage.Title}, {stage.Word}{(stage.Count is { } count ? $", {count} criteria met" : "")}";

    /// <summary>A share as a bar: the count beside it says the same in words.</summary>
    static Grid Bar(int part, int whole)
    {
        var bar = new Grid { Height = 5, VerticalAlignment = VerticalAlignment.Center };
        bar.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(part, GridUnitType.Star) });
        bar.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(Math.Max(0, whole - part), GridUnitType.Star) });
        var track = new Border { Background = B("border-strongBrush"), CornerRadius = new CornerRadius(2.5) };
        Grid.SetColumnSpan(track, 2);
        bar.Children.Add(track);
        bar.Children.Add(new Border { Background = B("textBrush"), CornerRadius = new CornerRadius(2.5) });
        return bar;
    }

    void OpenStage(UIElement below)
    {
        if (stageDetail is { IsOpen: true } open) open.IsOpen = false;
        else if (thread.Stage() is { } stage) stageDetail = StageMark.OpenDetail(below, stage);
    }

    // ---------- in the column ----------

    /// <summary>The stage, a click away from its criteria, then the checklist's steps, each with its state as a word.</summary>
    void SideProgress(ThreadStage? stage)
    {
        if (stage is null && steps.Count == 0) return;
        sideRows.Children.Add(SideHead("Progress", ""));
        if (stage is not null)
        {
            var body = new StackPanel();
            var title = Text(stage.Title, "textBrush", "Text13", wrap: true);
            title.FontWeight = FontWeights.SemiBold;
            body.Children.Add(title);
            var state = Text($"{stage.Icon} {stage.Word}{(stage.Count is { } count ? $" · {count} criteria met" : "")}");
            state.Margin = new Thickness(0, 3, 0, 5);
            body.Children.Add(state);
            if (stage.Criteria.Count > 0) body.Children.Add(Bar(stage.Met, stage.Criteria.Count));
            foreach (var (label, text) in new[] { ("Waiting for ", stage.WaitingFor), ("Next: ", stage.Next) })
            {
                if (string.IsNullOrWhiteSpace(text)) continue;
                var line = Text(label + text, wrap: true);
                line.Margin = new Thickness(0, 6, 0, 0);
                body.Children.Add(line);
            }
            Button button = null!;
            button = SideButton(body, Said(stage), () => OpenStage(button), "Click for its criteria");
            sideRows.Children.Add(button);
        }
        if (steps.Count == 0) return;
        var done = steps.Count(s => s.State == StepState.Done);
        sideRows.Children.Add(SideHead("Checklist", $"{done} of {steps.Count} done"));
        // The one it works on is among those shown.
        var from = sideAll.Contains("steps") ? 0 : Math.Clamp(done - 1, 0, Math.Max(0, steps.Count - SideFew));
        foreach (var step in steps.Skip(from).Take(sideAll.Contains("steps") ? 200 : SideFew))
        {
            var word = Text(step.State switch { StepState.Done => "Done", StepState.Running => "Now", _ => "To do" }, step.State == StepState.Running ? "textBrush" : "mutedBrush");
            word.Margin = new Thickness(10, 0, 0, 0);
            DockPanel.SetDock(word, Dock.Right);
            var text = Text(step.State == StepState.Running ? step.Doing : step.Text, step.State == StepState.Pending ? "mutedBrush" : "textBrush", "Text13");
            if (step.State == StepState.Running) text.FontWeight = word.FontWeight = FontWeights.SemiBold;
            sideRows.Children.Add(new DockPanel { Margin = new Thickness(0, 3, 0, 3), ToolTip = step.Text, Children = { word, text } });
        }
        SideMore("steps", steps.Count);
    }
}
